# Architecture

## Local Linux installation

`scripts/install.sh` builds the application and process sample in Cargo's
release profile. Cargo-about resolves the locked crate graph for each shipped
executable on the host target, applies the license allowlist and produces HTML
notices before the script writes installed files. System libraries and
development tools remain provided by the host.

The installed entry points are `bin/retrowork`, `bin/retrowork-uninstall` and
the XDG desktop launcher with its icon. The uninstaller uses its own prefix
so it runs after the checkout has been removed. Compiled modules and toolkit
assets are part of the application.
With `--samples`, startup resolves `share/retrowork/packages` relative to the
actual executable's prefix. The loader resolves resources and the sample
process executable inside their packages. An explicit package root replaces
the default. The working directory is irrelevant to default package
discovery. The executable embeds its version, build profile, target and
compiler for the CLI and a standard workbench dialog.

Install and uninstall serialize file changes within a prefix. The script
checks every destination before writing and publishes the launchers after
their inputs. The prefix stores hard links to installed files so a retry can
recognize them by file identity. Updates keep both the current and pending
file identities until publication completes. The hard links require one
filesystem for the records and their destinations. A default install may
also publish a symlink in a user-owned PATH directory. The installer records
its destination before creating it so a retry can finish publication.
Uninstall removes the launchers first and
leaves replacements in place even if an old ownership record still exists.
It removes that record and continues uninstalling. Explicit purge also
deletes the user's default settings, state and recovery directories.

## Rust workspace release scenario

The native runner extends the editing scenario through Cargo, debugging,
project search, Git and recovery in one private copy of the fixture. Projects
discovers the workspace and drives build, test and launch selection. The Rust
plugin supplies rust-analyzer and debugger integration. Search and Git open
or compare the same source documents used by editing and persistence.

The runner restarts the application with the same state directory. It checks
that the saved source and Git commit survive a normal restart. After an
interruption, it checks that Restore recreates the dirty editor revision,
leaving the committed disk revision intact until Save. Manifest and analysis
faults use Project Health during the original session. Fault injection changes
only the private fixture or its subprocesses. The workflow uses real XTEST input for the workbench controls.
The coverage gate measures the production packages listed by
`scripts/coverage.sh`. The fixture crates and visual workflow are outside
that line-coverage measurement.

## Layers

```
apps/demo ──────────────► crates/workbench (GPUI) ──► crates/platform ──► crates/host
   │                                                     ▲
   ├──► plugins/editor ──────────────────────────────────┤
   ├──► plugins/projects ──► plugins/editor ─────────────┤
   ├──► plugins/git ──► plugins/projects ────────────────┤
   ├──► plugins/cargo ──► plugins/projects ──────────────┤
   ├──► plugins/ninja ──► plugins/projects ──────────────┤
   ├──► plugins/language-server ─────────────────────────┤
   ├──► plugins/rust ──► plugins/language-server ────────┤
   ├──► plugins/logs ────────────────────────────────────┤
   └──► plugins/log-stats ──► plugins/logs ──────────────┘

packages/*                       data and processes loaded at run time
plugins/external-sample          separate executable, JSON lines on stdio
crates/testkit                   tests and gate runners; depends on all of the above
```

- **`retrowork-host`** holds everything that touches files or starts programs,
  as [works](#files-programs-and-the-window) that run beside the files. It knows
  neither the platform nor a window.
- **`retrowork-platform`** has no UI toolkit dependency. It resolves modules,
  activates them, holds what they contributed, and keeps workbench state
  (open documents, active views, status, output, event trace). It also
  persists state and runs process plugins.
- **`retrowork-workbench`** draws a `Platform` with GPUI and turns pointer and
  key input into platform commands and view events. It contains no feature
  logic.
- **Bundled modules** (`plugins/editor`, `plugins/logs`, `plugins/log-stats`)
  depend only on the platform. They describe content with view models (tree,
  table, text, properties, source); they never see GPUI.
- **The demo** composes these: bundled modules, packages from a directory,
  a state file, one window.

## Files, programs and the window

A window works on files that need not lie on its own computer. All code that
reads files, writes them or starts programs therefore runs beside the files, and
the window only sees messages.

- A **`Place`** has files and can start programs. Code can only touch a file with the
  place that it is handed. `Place::this_computer` has the real ones; `Place::with_files`
  and `Place::without_programs` take any other `FileSystem`.
- A **`Work`** is a value that a window sends to a place, where `Work::run` gets
  the place, answers once and may tell events and take requests before that. A
  `Question` is a work that only answers. The crate of a module names them in its
  function `works`, so that a program without the module's window side knows them
  too. `Module::works` calls it.
- A **`Route`** leads to a place: directly to one in this program, or through a
  `Connection` to a helper program, which runs the same works. A connection is any
  pair of byte streams. Each work has a stream of its own on it (yamux), so a slow
  one holds up no other, and its messages are CBOR.
- A **`Host`** is what modules get in the window: `ServiceAccess::host` for the
  project and `ServiceAccess::own_host` for the files of the user, such as the
  settings. `Host::ask` and `Host::start` return at once and call back on the
  window's thread, with the services of the module. Dropping the returned `Running`
  ends the work. `Host::start_aside` calls back where the news arrive, for news that
  take long to be worked in.

Clippy refuses all other ways to files and programs (`clippy.toml`). Each crate says at its
root that it keeps to that, and a source rule finds a crate that forgets to. What runs
before there is a window, such as finding out whether another one is open, is an exception
that gives its reason in the code. So are the libraries that read a disk themselves, such
as Git's: they run in works, beside the files.

Debug builds send the messages of works in this program through their encoding as
well, and refuse a work that its module does not name. A work that panics, or whose
connection breaks, ends with an answer that says so: `Work::lost` makes it from the
reason.

At most eight messages of a work wait for the window; the work waits with the next
one. Requests to a work never wait: one that takes none for 4,096 requests is ended.

A place knows its programs and works. `Route::close` asks all to end and waits for that;
`Route::kill_programs` kills the programs at once. A work that starts a program without
`retrowork_host::task`, such as one on a terminal device, tells the place with
`Place::start_program`. What has to come before all works,
such as taking back an edit that a crash has interrupted, is named with
`Works::before_all`. `programs::launch` starts what goes on without RetroWork, such as
the terminal of the desktop.

A module can share something with the works of all modules: `Works::share` takes any
value, and `Place::shared` finds all of a type beside the files. This is how the works of
Projects find the providers of the build tools and what is known of a language.
`Host::shared` finds the same in the window.

Paths travel as text. `RawPath` is for names that were found on a disk, which need not be
UTF-8.

`WatchFiles` of the platform tells a window which of the files that it shows have
changed. It watches their folders, so it sees a file that is removed or replaced, and
tells a change once nothing has touched the file for 50 ms, because many tools empty a
file before they write it. One that is written all the time is told once a second. It
holds a watcher of the system only while it has files to watch, because each user has
few of them. If there is none left, it asks again a second later.

`Walk` goes through a folder and all below it without what ignore files leave out, on
any `FileSystem`. It reads a folder only when what comes after it is asked for, so whoever
watches each folder that it names misses no change. `Rules` tells of a single path whether
it is left out.

`Alarm` calls code of the window at a time that it chose, for all that is due by then.

A work can go on for a while after its window has let go of it, and find out then that
something is lost that the user did, such as a last change that cannot be written.
`Work::unheard` says what the user has to know of a message that nobody heard. The window
shows that, or tells it in a dialog before it closes. When the module knows that nothing
can be lost, it lets go with `Running::dismiss`. This also counts for what was told before
and not heard.

Before the window opens, the platform reads its settings, packages and state itself.

Tests hand a platform other files with `PlatformBuilder::files`. `Memory` is a file
system that follows the rules of Linux and can lose its power: `Memory::after_crash`
gives what the disk would have then, which is all that was synced and any part of the
rest. `Guarded` lets a test refuse or hold single uses of another file system, such as
the write to a full disk, or one during which another program changes the file.

### The helper

`retrowork-helper` (`apps/helper`) is the program that does the works where the projects
are, when that is not the computer of the window. It has the works of all modules that a
window can ask for beside its projects, and no user interface. Both programs are made of
the same sources, and tell each other of which ones (`RETROWORK_SOURCES`); a helper of
other sources is refused, because the messages could differ.

The helper is built without what only a window needs. The platform and each module with
works have a feature `window` for that, which is on by default. Without it a crate has its
works and what they use; `Module`, `Shell` and all views need it, and so do the libraries
that only they use. A module keeps its window side in `src/window.rs` and `src/window/`,
the platform in single modules. Files of modules behind the feature do not count for
`RETROWORK_SOURCES`, so a change to a view neither builds the helper again nor copies it.

`retrowork_host::reach` brings it there. All that it needs is a way to run a shell there,
such as `ssh` or `podman exec`. The shell looks for the helper of this version in the cache
folder of the user, takes it from its input if it is missing, and becomes it. Nothing has
to be installed, and nothing listens on the network.

The process that the shell becomes only passes bytes on, to a second one that serves the
window and goes on when the connection is gone. A `Line` is the stream between that one
and the window. It outlives its connections: each end keeps what the other one has not
confirmed, up to 8 MiB, and sends it again over the next connection. So no work notices
that the network was away. A helper that nobody comes back to ends after three days, and
a new window of the same place ends those that a killed window has left.

Some things need a process of their own. The program that is there already does them when
it is started with the right words, so nothing else has to be installed: `errands::main`
comes first in RetroWork and in the helper. It asks the question of an `ssh` or a Git that
has no terminal (`retrowork_host::ask`), and supervises a debug adapter.

A window asks for the home folder of the user there, and what else it has to know of the
computer, when it starts: `Shell::computer`.

When a text changes, only the change travels, to a language server and to the works that
read unsaved sources: `TextChange` finds it by comparing two versions.

Tests of the window can send the works of the project through such a connection in the
same process: `RETROWORK_TEST_HELPER=MILLISECONDS` says how long every byte needs each way.
The full check runs them so without a delay.

### Projects on other computers

The plugin `remote` (`plugins/remote`) leads a window elsewhere. `Options::remote` in the
application makes its `Elsewhere` from the option `--on` before there is a window: the
name, the `Target` that it stands for, and the `Line` whose far end is the helper. The
route of the project's works begins at this `Line`, so they can be asked for at once and
wait until there is a connection. If any of that fails the program ends; it never falls
back to the files of this computer.

One work of the window's own computer, `StayConnected`, carries the `Line`. It starts
`ssh`, `podman` or `docker`, copies the helper when it is missing, and tries again when the
connection breaks, after pauses from one to thirty seconds. An attempt in which nothing is
heard for thirty seconds ends, and each time the next one gets twice as long, up to two
minutes. The time in which the user has to answer something does not count. Before the first
connection the user waits for it, so a failure and each question of `ssh` open a dialog.
Later the status bar tells about them. A dialog opens only when the user clicks there, and
then also for the questions that follow in the same attempt.

Each session has a random name. The window writes it into its state folder before it
starts the helper and deletes it after both have ended as they should. So the next window
of the same place ends the helper that a killed window has left, and deletes the files that
a killed helper has left.

`Shell::computer` has the name of the other computer. What needs the user's desktop
looks at it: paths are chosen in a list of our own (`workbench.paths`), other programs are
not asked to open files, and an external terminal gets the words of the `Way` before its
shell. Git and `ssh` can be told which program asks the user. There it is the helper itself
(`retrowork_host::ask`), and the question reaches the window as an event of the work that
needs the answer. `Platform::program_question` has the first one without an answer. The
window shows it as soon as no other dialog is open, so none is lost.

A web address of the other computer itself goes through a port of this one. `StandForPort`
listens here, and starts `CarryBytes` there for each connection. At most sixteen messages are
on the way in each direction, so a slow program slows the one that it talks with and nothing
else. `LendAgent` does the same the other way round for the SSH agent of the user:
`TakeCalls` listens there, and each caller is connected with the agent here. Only the
container of a project gets that. `ssh` does it itself where its settings say so.

A `Target` is what the user names, and a `Way` how a shell runs there now. The way to a
computer is always the same. For a container, each attempt first asks the engine, `podman`
or `docker`. Its answer has the user, the variables and the folder that programs need
there, in the labels that tools for `devcontainer.json` leave. The first attempt of a
window starts a container that has stopped. Later the user has stopped it, so the works
that ran there are over and the window offers to begin again.

The target `devcontainer:PATH` is the container that a project describes. The program
`devcontainer` finds it or makes it, which is part of the first attempt. What it prints
goes to the Output. Such a container is there for one window and stops with it, together
with the others of its Compose project, unless its description says otherwise. The window
does not wait for that. A process with the name of the project among its words stops them,
and the next window of the project waits until that process has ended. The path is made
canonical first, so a project has one window whichever way leads to it. The container of a
linked worktree also gets the folder with the data of Git, at the path that the worktree
names.

A window begins again by becoming a new process with the same state
(`Shell::request_restart`). Files on the command line of the first one are not opened once
more. The state that it leaves says so, and then the next window restores unsaved texts
from the recovery files without a question. The user is only asked about a text that those
files do not have, because it is too large or nothing is kept.

## Terminal

`plugins/terminal` runs shells, and `plugins/terminal-view` draws them. The program and
its pseudoterminal are beside the files, in the work `RunInTerminal`. It sends what the
program writes in blocks, and who is at work there when that changes: the name of the
program in front and the folder of the shell. If no variable there names a language, as in
most containers, the work sets `LC_CTYPE` so that programs know that the terminal shows
any character. The screen is in the window. A `Screen`
keeps the grid of cells with the terminal library, which takes in the blocks on the
thread where they arrive; the view takes a `Picture` of the visible rows when it draws.
The window hears of new text once until the next picture, so a program that writes a lot
causes one redraw at a time, and the program waits when the window falls behind.

Closing the window of a terminal hangs up, as other terminals do, and kills what is
still there two seconds later. Before a terminal is closed or cleared, the work is asked
who is at work there, so that the user is asked first if a program would end.

Projects finds beside the files where a shell starts, what it is and which variables it
gets (`FindTerminalCommand`), for the terminals in the window and those of the
desktop. The view gives every key
to the terminal that has the keyboard before the shortcuts are looked up;
`KeyPress::meaning` decides which ones the application keeps. Names of files are
looked up from the folder of the shell and the seven above it, because Cargo
names files from the root of the workspace. The question `FindNamedFiles` does that
beside the files, for the output of tasks as well, and a name becomes a link when its
answer is there. `NamedFiles` keeps the answers.

A program that is to run in a terminal starts with the Build action on the
same scope, so its problems are listed and a failure ends it there. When the
build succeeds, Projects gives a `TerminalProgram` to the function that the
Terminal module registered with `ProjectWorkspace::show_programs`. It is no
task: Stop does not end it, and other actions can start while it runs. The
provider plans Run with `Request::in_terminal` for it. The tab keeps what the
program wrote after its end.

`MenuContext::Content` is the context menu of a view that a module draws itself.

## External terminal

Projects resolves the active root and tree selection when the command
runs. Cargo supplies shell variables from the same project facts used
to pin its tools. The command of the shell comes from the computer of the project, and
the terminal starts on the one of the user (`OpenTerminal`), with literal
arguments. That work reaps the launcher after its exit. The shell command sets its
directory and toolchain after delegation to a terminal server. Projects reports
failures of the launcher in the status bar and Output. An independent
process group keeps the launch out of project task cancellation and
workbench shutdown. The lifetime of the shell and window belongs to the
terminal. Neither active configuration contributes environment variables.

## Git status

Git is a plugin of its own, `plugins/git`. It asks the service of Projects for the
open projects, their tests and their languages, and Projects does not know it: Git
registers with that service to mark the rows of the project trees
(`FileMarks`) and to lead through what the tests leave out of a review (`Gaps`).

The Git plugin maps each configured project root to the nearest Git
worktree and shares one snapshot among projects in the same worktree. Nested
projects use their nearest repository, and linked worktrees use their own
index and HEAD. The repository reader is independent of the workbench and
uses gix for both sides of the index and for ignore and attribute processing.

Everything that reads a repository or starts Git runs beside the files of the
project, in works of `plugins/git/src`. `WatchGit` is the one that
goes on for as long as the window is open. The window tells it what it shows: the
open projects, the file in front and the worktrees under review. It collects such
requests for 120 ms, reads everything every two seconds, and tells only what is
another one than before. A fresh read picks up externally replaced indexes and
refs, including those outside the visible project tree. Each request has a number,
and all news say which request they have seen, so the window knows whether a
write of its own is in them. Without a project, a file or a review it waits.

The marks beside the lines need the text of the editor, which changes with each
key. So the work tells only the text that Git has of the file, and the window
compares it on its own computer (`CompareLines`). Shown marks stay
while a comparison is pending and after a tab change. The platform moves them
with each edit, and the next result replaces them. They are cleared first only
when the document's file changes. Gutter comparison
uses the in-memory text and applies built-in Git normalization before comparing
it with stage zero. Deletions are anchored on the next surviving line or the
last line of the buffer. Repository errors retain their reason in Changes or
in the status bar.

Status limits both the encoded index and the expanded version 4 paths to
32 MiB. Split indexes report limited status because the merge would open an
additional index outside the checked snapshot. Before building an in-memory
index from HEAD, it checks byte and depth budgets and a separate cap
of 10,000 committed entries, including directories. A scan stops at 10,000
changed or ignored paths, a 32 MiB dirty-file comparison, or a cooperative
three-second deadline. When a limit is reached, the status bar
reports it and the repository keeps its branch label. Changes shows up to 500
files of a worktree. The Projects root shows up to 500 deleted paths. Gutter
comparison accepts UTF-8 text and index blobs up to 1 MiB and shares the
editor's 256-mark budget. Materialized files under collapsed sparse index
directories report unavailable gutter comparisons.

The Blame pane asks a question of its own (`FindOrigin`), because the history of a
line can take longer to read than the status. It is asked once the caret rests.
A question about another line ends the one before, and only one is answered at a
time. gix gets the text of the editor, normalized as Git
would store it, on top of the last commit, so that lines without a commit are
those the user changed. An answer is shown only while the caret is still on that
line of that text.

The History pane reads each list in a work of its own (`ListCommits`), which sends
the commits in parts and ends when another list is asked for. The walk for a file goes back
through its versions by their object ids and compares texts only for a commit that
changed the file, to find a rename or to move the rows on. Of a merge it follows
only the side that the file came from. A list is read again only if a branch or a
tag moved.

Each Projects tree uses its project's worktree snapshot, including when a
parent and nested repository both track a path. Changes identifies rows by
worktree. At dispatch the editor must still resolve a regular working file
to the path checked when the request was queued. Symbolic links show a reason
when opened. Ignored files are omitted from Changes. Submodule commit
changes appear in the parent repository without scanning the submodule's dirty
files. Gix pairs staged renames by object identity or by at least 50% content
similarity. Similarity checks are limited to 256 candidate pairs and blobs of
at most 1 MiB. Unmatched renames and unstaged moves appear as separate added
and deleted paths.
External filter and diff programs are excluded from automatic
refresh. When a path requires an external clean filter, status and the
gutter report that its content comparison is unavailable.

### Change review

A review is a `ReviewModel`, which the workbench draws. `BaseKind` tells it what the
texts are that the files can be compared with: states of the project, single commits,
or the versions in the [local history](#local-history) of one file.

The review of a project is a document of the kind `git.review`, whose resource is the
root of a worktree. Its model lists the changed files, each with the text of the
chosen base, the working text and the changes between them. With the last
commit or the index as the base, the check marks say what of a change is in
the index. With an older commit they say what the user reviewed.

The right side of a file is not a copy. The review *holds* the ordinary
source document of the file: `Shell::hold_document` opens it without a tab,
and the front end draws its one editor inside the review. The held document
with the keyboard is the active document, so commands, language services,
status texts and recovery treat it like a file in a tab of its own. A
document without a tab closes with the last review that holds it, unless it
has unsaved edits, which give it a tab. A jump to a place in a file stays in
the document in front when that shows the file. Opening a file always gives it
a tab.

`retrowork_platform::changes` compares two texts, and
`retrowork_platform::review` turns the changes into rows: equal lines beside
each other, and empty room on the side that lacks lines. The workbench stacks
the rows of all files in one scroll. It lays out editors only for the files in
view and places each editor at the height of its first visible row. Room for
missing lines, removed lines and hidden lines is a spacer in the editor, so
the text, caret and selection stay those of the file. Each edit is compared
again before the next frame, which the size limit of a text keeps short. The
rows above the caret keep their place.

`review.side-by-side` says whether a review shows two columns. The command that
switches writes this setting, so the choice holds for all reviews.

The row for hidden lines names the declarations around the next change. `heads`
finds them on each frame, by the indentation of the lines above. A parser would
need more time for that than an edit has, and would not know every language.

The line above a text (`sources/crumbs.rs`) names the code around the caret in the
same way. The list of a part has the declarations of the same block (`beside`); a
syntax tree, read when the list opens, only tells which lines are in the middle of a
text. The names of the folders before them come from `Shell::named_folders`: Projects
sets it to the open projects and their libraries, with the command that shows a path
in its tree. The title of the window uses these names, too.

The plugin puts the files in the order to read them (`plugins/git/src/window/order.rs`).
The dependencies between the units of the project tell which code comes first.
Until the project is known, the files are listed by their paths. The front end
keeps the text in view where it is when the order changes.

Changes that make the same edit fold into the first of them. `edits` compares
the words of each change and gives the text that goes and the text that comes,
without the words around them. Two edits are the same if these texts agree in
every character. One that names nothing, such as a new number, sign or
indentation, does not count, because its effect depends on the line. The
workbench groups the edits of all files in the review. From three on, the
layout may hide all but the first one, together with the unchanged lines around
them. A change that was visible stays so, which means that nothing disappears
while the user types.

`Whitespace` says whether two lines differ that only have other white space. The
plugin reads it from the setting `review.ignore-white-space` and sends it with the
files to read, so the files come with the changes that count. A
`ReviewFile` carries it for all later comparisons: with the text of an editor, and
with the text that is staged or reviewed when a change is checked. What a check
takes is therefore what the user sees. A file counts as reviewed once only such
changes are left, and as partly staged.

`moves` finds code that changes took from one place to another. It looks for
runs of changed lines that are equal apart from the blank space around them, in
the texts on disk of all files. Runs with a few other lines between them are one
move, and the words that differ there are marked. Such code has at least two
lines and 50 letters or digits, since shorter code is often equal by chance:
most of what was found below that in 1,500 commits of ripgrep had not moved.
Changes that are hidden because the user reviewed them take part in the search:
code does not turn into new code when the place that it left is reviewed. The
workbench looks again when a file on disk changes, and follows the lines through
unsaved edits.

A review can show uses beside the changes. The language plugin finds them and
sends `ReviewEvent::ShowUses` to the review in front, so neither plugin depends
on the other. It asks the server for the symbol around the caret, then for the
incoming calls of a function, and for the references of anything else or when
the server cannot tell calls. A function that implements one of a trait in the
project also has the calls of that one, and the function of a trait has its
implementations. The lines are those of the texts that were open
when the user asked. `FileUses::in_text` follows them through later edits, and
a line that is gone is no longer a use. The review lists the files that have
any, also without a change, which is `FileChange::Unchanged`. Such files have
no check box and do not count as files to review. They stay in place when the
user edits them, and are dropped with the uses if nothing in them changed.

`WatchGit` reads the review with the status of the worktree and reads a
file again only when it changed on disk or in the index. The first message has the
whole review. The later ones have only the files that are other ones now
(`Fresh`), and a text that several files share travels once (`OnceEach`). Texts are read as Git
would check them out, with line endings and built-in attributes applied and
without external filters. A file with unsaved edits remains in the review, and
so does the one that the user is in after its last change was undone there,
which keeps undo at hand. A commit or a discard from the Changes list ends
that, and the review goes on to the next file.

A text is limited to 1 MiB and 20,000 lines, and a review to 500 files and
64 MiB. Files beyond the limits, binary and non-UTF-8 files, links, submodules
and files that need an external filter are listed with the reason.

### Files that Git could not merge

With the status `WatchGit` reads what Git left to the user: the operation that
waits, what the two sides are called, and the files that Git could not merge.
Their versions come from the index, which also remembers them of files that are
resolved by now. So these stay listed, and can be taken back, until the operation
ends. After a commit Git still remembers them. They count only while an
operation waits or a file is unresolved, and a stash that did not fit has files
without an operation.

A review shows these files first and compares each with the side that is checked
out. While one side has no such file, it is compared with what both sides started
from, which shows what gets lost with the file. `compare_merged` finds the
conflicts by their markers in the working text. In the old text it puts what both
sides started from in the place of each, below an empty line for the title, so
that both columns have the same rows. The markers stay ordinary text that the
user can edit, and lines that only look like one are left alone. A choice
replaces them with one edit in the editor. `combine` joins what both sides changed
in the same lines if their changes do not touch.

Checking such a file runs `git add`, and is refused while a conflict is left.
Unchecking runs `git update-index --unresolve` on a copy of the index and leaves the
file on disk alone. A file that was deleted for it returns. A side of a file that is
no text, or that the other side does not have, is written from the index. If the
file is none of the versions that Git knows, the user changed it, and a question
comes first.

### Reviewing since an older commit

A comparison with an older commit has every file that differs between that
commit and the worktree, no matter whether the difference is committed, staged
or only saved. Edits that are not saved follow in the editor. For a branch the
commit is the merge base with HEAD, so changes that only the other branch has
stay out. If a local branch is behind the remote branch that it follows, the
nearer merge base counts. The trees are compared once per pair of commits. The
status of the worktree adds the rest, and a rename keeps the path that the
file had in the older commit.

A single commit is shown inside the present files, too. `without_older` takes
its changes out of the text that the last commit has, and the result is what the
file is compared with. A line that came with the commit and was changed again
later is in both texts, so it is no change of this one. A line that the commit
took out is one, whatever stands there now. So every line that differs in the
whole branch is shown with one of the commits. The text comes from the last
commit and not from the disk. Otherwise an edit would disappear from the review
as soon as it is saved. The walk through a branch leaves out merges and what
came with them.

`Reviewed` in `retrowork_platform::changes` tells what the user has seen. It is
a pair of texts: the file without the reviewed changes and with them. Applied to
a comparison, it follows each reviewed line into both of its texts. The result
is the older text with the reviewed changes, and what differs from the working
text is left to review. Nothing depends on commits or line numbers. So the marks
survive a commit, an amend, a rebase and another base, and an edit of a reviewed
line opens that change again. All comparisons of a file share its marks. What is
ticked in one commit is also reviewed in the whole branch, and to untick it in
one place leaves what only other comparisons show.

Not every change has lines. The marks also keep facts that the user has seen:
the name that the file had, whether it can be executed now, and the ids of
contents that cannot be shown. A comparison says which of them it has, and the
file is reviewed once all are seen, too.

Marks belong to a branch of a repository, or to a worktree without one, and
all worktrees share them. They are in the folder `reviewed` of the state
directory, one JSON file for each marked source file. That folder is on the
computer of the user, wherever the project is, and so is the work `KeepMarks`, which
writes a mark after its change and removes those of deleted
branches. The files of a comparison and their marks come together there, too
(`FindLeft`), so what the user has seen never leaves their computer. A review that is
about to stage and one that marks what was seen use
the same events, and `Boxes` tells the front end which words to use.

### Git writes

Each write is one work beside the files (`WriteIndex`, `WriteFile`, `MakeCommit`,
`UndoCommit`, `DoTask`), and the window starts them one after another. A write that
has begun goes on to its end, also when the window closes, which waits for it.
Whole-file stage and unstage use native add and reset with literal
paths. The selected worktree controls which index these actions and the
commit field address. File staging reads disk, after the file was saved
exactly as its editor has it. A check box in Changes shows what the user asked
for at once. The files that wait are written together, one worktree at a time,
and the box turns back when Git refuses. A commit asked for meanwhile starts
when they are written; it is dropped when one of them could not be saved or
staged, because it would not hold what was checked. Commit and Amend run native
Git with a message file and no paths, so Git selects the index snapshot and
uses the user's identity, hooks and signing configuration. Hook and signing
diagnostics stream to Output. A failed attempt keeps the message for retry.
Git may refresh index metadata on failure while preserving staged entries.
Post-commit hook behavior follows Git, which runs it after updating HEAD.
Interactive signers need their own prompt or agent because Git runs without
terminal input.

The review stages text, not patches. For a change it takes the staged text of
the file, puts the chosen lines of the working file into it, or the lines of
the last commit back, and makes the result the file's new index entry with
`git hash-object` and `git update-index`. The write is refused when the index
entry is no longer the one the text was made from. Unsaved edits are saved
first, exactly as they are. The review shows the new state at once and runs
its writes one after another. If one fails, it shows the state that Git
reports, with the reason in the status bar and in Output.

Index writes hold Git's index lock from validation through publication. The
runner uses a private index copy and publishes it only if the operation
succeeds and other entries stay unchanged. Status and actions use the native
worktree index. A gitoxide-only index override does not redirect the
workbench. Writes refuse symlinked indexes and file or directory collisions
that would affect other paths. A post-index-change hook runs against the
published worktree index. Clean filters and these hook notifications can run
to completion while the IDE streams their diagnostics to Output. Ordinary IDE
shutdown waits for active Git work to release its lock. File mode changes are
handled by whole-file actions.

Undoing a change in the review is an edit of the open document. Discarding a
changed file there replaces its text with the base as one edit, saves it and
unstages it, so the editor can undo it. If the staged version differs from the
file, the editor could not bring that one back. Then it is discarded as in the
Changes view.

Discard Changes in the Changes view works on saved files and brings them back
to the last commit, in the index as well. The dialog names the file, and says
so when something that is staged is lost, too. A new file is deleted. A file that is
gone from disk comes back without a question as it is staged, and stays staged.
Only one that is not in the index either comes from the last commit.

`Found` is what a question is about: the entry of the last commit, all entries
of the index, also those of a conflict, and the time stamps, size and inode of the
file on disk. It is read again before anything is written, and the answer
is refused if it differs. This holds for files of any content and for taking one
side of a conflict. The new index entry is made in the private copy of the index and
the file is written from there, so the index is published only when the file is in
place. Git writes the file into a temporary folder beside the old one, which a
rename then replaces. If Git fails, for example in a filter, both stay as they
were.
Taking one side needs an open conflict. Once a file is resolved the index has the
decision in place of the sides, so a side is refused, and the review has no buttons
for it. Discard Changes then only brings back a file that is gone from disk.
A whole-file discard can restore a regular file that was replaced by a
symlink. Conflicted paths and directory or submodule discards are outside
this flow.
The platform checks open editing sessions and pending saves before discarding
and keeps matching editor buffers read-only until the action finishes.
A file reservation also blocks IDE saves while Git replaces the file. External processes can still write working files.
An editor draft remains in its session and never participates in a Git write.
The Changes field and action result flag unsaved text in the target worktree,
including open hard links to tracked files elsewhere on disk, even when
those files have no Changes row. If a status scan is incomplete, the warning
also includes external drafts whose relationship to the worktree is unknown.
After a write attempt the window has `WatchGit` read everything again.

### Branches and remotes

The Git menu and branch indicator share commands that resolve the active
project to its nearest worktree. The picker reads local and remote-tracking
refs with gix (`ListBranches`). It skips symbolic aliases and branch
names that cannot be passed to the runner as UTF-8. It shows up to 100 matches
at once and rejects a scan exceeding 10,000 refs of either kind. A picker
opened for a different worktree cannot start a write.

Native Git runs switch, fetch, pull, push, stash and what ends a merge or a
rebase (`DoTask`). Continue makes the commit of a merge
itself, with the message from the commit field or the one that Git prepared. For
anything else it runs `--continue` with the messages as they are. Skip and Abort ask
first. These three are about the worktree of the review in front, else of the
active project or of the row chosen in Changes. Whatever stops at conflicts brings
Changes to the front and opens the review at the first file to decide.

The source Git of the Output pane keeps the latest command's bounded output and exit state, and comes
to the front only when that fails. Git actions are serialized with index and
commit actions. Cancellation signals Git's process group. Once it exits, the
workbench releases the document lease and rereads Git and editor state.
Cancellation leaves any changes Git already published in place.

The list of branches takes the keyboard before the branches were read, and an Enter
that comes too early waits for them. The branches that the reflog of `HEAD` names come
first, the last one of them on top. The other local ones and then the remote ones
follow, each by the time of their last commits. `matching_names` finds them as the
palette finds commands: by the beginnings of words or by three letters in a row, so
that the name of a new branch seldom looks like that of another one.

Switch protects ignored paths and does not allow Git to guess the branch. It lists a
remote branch only if the local one of that name does not match, too. Taking it leads
to that local branch, or asks Git to create one that tracks it. New Branch
creates and switches at HEAD. Merge Branch and Rebase Onto choose from the
same list without the current branch, and never stash changes by themselves. A
merge calls the branch by its short name, which Git puts into the message of
the commit, or by the full one if a tag has that name, too. Cherry-pick and revert
start from a commit in the History pane, with its id, and stop at conflicts like a
merge. When a merge, a rebase or a cherry-pick leaves the branch at the commit where
it was, the message says that it has everything already. Undo Last Commit moves the
branch to the commit before with `git update-ref`, which refuses if another program
has moved it meanwhile. The index and the files stay as they are. Pull explicitly
fetches the configured upstream into a temporary worktree ref unique to that
operation. It resolves the commit before deleting the ref and merges that
commit in fast-forward-only mode. If both sides have commits, it asks for a
rebase onto the remote branch, or does what `pull.rebase` says. A competing
fetch can update its own refs during this process. The temporary ref is also
removed after a failed or cancelled fetch. The fetch fails if the branch was
deleted, even when the cached remote-tracking ref still exists. The merge
protects local ignored paths and skips autostash. A refused or cancelled pull
may leave remote-tracking refs updated by the fetch. Push follows the user's
configured push remote and refspec. A branch without an upstream gets one
through `push.autoSetupRemote`.

`WatchGit` also compares the branch of a worktree with its
remote-tracking ref, up to 1,000 commits on each side, and again only when one
of them has moved. A commit that only the remote side has counts as rewritten
if a commit here has the same author and time of writing, or if one here has
exactly the files of the remote branch. The others are the ones to pull.
Before a push replaces commits, a question names them, and
`--force-with-lease` with the commit that was compared makes Git refuse if the
remote branch has moved. Stash saves tracked changes and Pop applies the
latest stash. There is no remote editor or interactive terminal. Use
configured credential helpers, SSH agents or askpass programs for
authentication.

Before a worktree update, Projects saves the edits in that worktree exactly as they
are and waits for saves under way, with a question before if
`projects.ask-before-saving` is on. Git starts only if all of them succeed.
Projects then reserves the open files until the process exits. The existing editor
watch path adopts changes in clean buffers and reports missing files or conflicts.
External Git commands may still update the worktree. Changes made outside the IDE
are discovered by the periodic Git refresh.

## Modules and contributions

A module has a manifest (id, version, kind, required platform API version,
dependencies, extensions) and an `activate` function. Its version describes what
it offers to its dependents and is not the application's version. The platform:

1. Resolves manifests: duplicate ids, incompatible API versions, missing or
   mismatched dependencies and cycles reject a module, and a rejected module
   rejects its dependents. The order is deterministic and independent of
   registration order.
2. Activates accepted modules, core first, dependencies before dependents.
   Activation is transactional: contributions are staged and committed only
   if `activate` succeeds and every reference resolves.
3. Lists rejected modules with their reason in the Output, so a missing
   feature is explained.

A module contributes through `ActivationContext`: commands, menus, menu
items, context menu items, toolbar items, key bindings, docked views, document
factories, services (typed APIs for other modules) and extension points (data
hooks that other modules and packages fill). A menu item, context menu item,
toolbar item, key binding or extension may only refer to the module itself,
the core, or a declared dependency, so removing a module rejects its
dependents instead of leaving dead controls.

### Menus

`ActivationContext::menu_item` adds a command to a menu of the menu bar or of
a status label (`status_menu`), with an id unique in the menu and an order. A
line separates the hundreds of the order, so items that belong together share
one, whichever module adds them. The workbench (`workbench/menus.rs`) shows
every menu in the component library's `PopupMenu`, the popup of its `menu`
module, which has the keyboard while it is open. It takes the letter that
opens a menu with Alt from the title: the first that no menu before it has. A
command with choices opens them in a submenu, with the commands that change
them below. `ActivationContext::submenu` adds a menu that opens from a row of
another one, as those for the review in front and for conflicts open from the Git
menu. It has no row while it has nothing to show. `ActivationContext::optional_menu_item`
adds an item to a menu of a module that the item's module does not depend on, as Comments
does with the assistant's review in the menu of the review; without that module the item
shows nowhere. A command that hides itself
while it is unavailable (`CommandDefinition::hide_when_unavailable`) is left
out, and so is one that is about something that is not open, such as the actions
of Ninja in a Cargo project (`relevant_when`); any other disabled item carries
its reason. An open
menu follows changes of its commands. While one of its submenus is open it
waits with that, because the popup closes a submenu when its menu changes.
`ActivationContext::menu_key` names a key that the text editor handles itself,
such as Ctrl+Z, beside an item that does the same.

The items of the menu `MENU_START` are listed where documents go while none is
open (`workbench/menus/start.rs`): what can run now, with its shortcut, and the
choices of a command with choices that are not in effect, such as the recent
projects that are not open. A command that needs something to work on refuses
without it, so it is not offered there.

### Context menus

`ActivationContext::context_menu_item` adds an existing command to the context
menu of a `MenuContext`: `Editor` (the text of a source document),
`TreeNode(view)` (a node of a docked tree view) or `ListRow(view)` (a row of a
docked table view). An item has an id unique in its context, a title, the
command with its arguments and an order; there is no menu-specific command
logic. The command's availability rule decides whether the item is enabled,
and a disabled item carries the rule's reason. A command that has nothing to
do with the place is left out of context menus and stays in the menu bar:
`CommandDefinition::in_context_when` asks whether it belongs there, and
`in_context_when_available` leaves it out whenever its availability rule
refuses it. The commands of a language server are left out where no server
will answer them, but stay with the reason while the server starts or after it
failed. Activation rejects an item whose command or view belongs to a module
that is not the item's owner, the core or a declared dependency, and an id
used twice in one context.

The workbench shows the items in the popup of the other menus, with a line
between the hundreds of their order. An item of a tree can have a key
(`ActivationContext::context_menu_key`), which runs it for the selected row
while the tree has the keyboard, before a shortcut of the window with the same
key. A right-click on a node or row first sends
the view `TreeSelect` or `RowSelect` for the item under the pointer, so the
command and its availability see that item, not an older selection; a view
whose context has no items ignores the right-click. In the editor the
component moves the cursor to the clicked place (keeping a selection that the
click falls in, with its caret) and then asks for a menu; the workbench gives
it an empty one, which keeps the component's own menu hidden, and opens the
contributed menu at the pointer. It reads the clicked place from the component
(`context_menu_offset`) and, when an item is chosen, makes that place the
session's cursor while the command runs, so commands that read the cursor act
on the clicked word even inside a selection; the next frame takes the cursor
from the caret again. The menu key and Shift+F10 open the menu of the editor while it
has the keyboard, below the caret, and otherwise the menu of the item selected
in the tree or list pointed at last, below that item. Choosing an item records
it as operated (`ui.activate context.<context>.<item>`) and runs its command
through `Platform::execute`; Escape and a click outside close the menu, and so
does another selection in the tree or list that it was opened for. The trace
shows `context_menu.opened` and `context_menu.closed`.

The editor's Cut, Copy and Paste are commands of the Editor module that queue
`LineCommand::Cut`, `Copy` or `Paste`; the workbench answers with the editor
component's own clipboard actions. With nothing selected the component would put an
empty text on the clipboard. `workbench/sources/keys.rs` answers these actions
first then: it copies the whole lines of the carets and marks them on the clipboard
item, so that a paste puts them above a line. It does the same with the actions for
Ctrl+Left and Right, Ctrl+Backspace and Delete, and Home, whose places in code come
from `platform::steps`, and with Enter in a comment (`next_comment_line`). The key
bindings stay the component's. Undo, Redo and Select All
work the same way as Cut. Expand Selection reads the text once with the grammar that also
colours it, keeps the tree while the text stays, and remembers each step for Shrink
Selection. None of the others is bound to a key: Ctrl+X, Ctrl+C, Ctrl+V,
Ctrl+Z, Ctrl+Y and Ctrl+A remain the component's own, and the items only name them.

Limits: only docked views have tree and list contexts, not document tables
such as a log; the menu key does nothing while the selected item is scrolled
out of view; Run keeps its rule of running the active run configuration's
target when one is chosen.

The Language Servers view keeps the selected row by server name and folder.
Its row menu runs `language-server.restart-server`, which restarts only that
server through the same `LanguageServers::restart` that Tools > Restart
Language Servers runs for all of them.

Services also retain their owner. Activation checks service dependencies;
command handlers, availability predicates, document/view events and queued
worker completions retain module-scoped access. Only the host has unrestricted
service access. `Registry<T>` stages contributions and retains their owner
through disposal. `ModuleResource` provides explicit, nonblocking shutdown
in reverse activation order, including resources staged by rejected modules.
Closing the platform rejects commands and input, closes the inbox, then stops
resources. Source loading and project tasks participate in this lifecycle.
This is trusted native code without isolation or hot unload.

A `Guard` (`crates/platform/src/guard.rs`) calls the code of modules under
`catch_unwind`. `ActivationContext` wraps each view provider, document factory, observer,
session state and status label as it is registered, so all calls from the platform, the
workbench and other modules are covered, also those that draw the window. Commands and
completions are called through the same guard. A `ModuleGuard` is the guard of one module.
It is part of each `Contributed` value of a `Registry`, and renderers use it in the functions
that they hand to GPUI. The guard also knows which module runs now, which `Caller` keeps for
a reply. The reply also gets the services of that module and not of the one that calls it. So a panic counts for the module that wrote the code. The first panic marks it as
`ModuleState::Failed` in the `ModuleDirectory` and queues the message for the user,
because the platform can be in the middle of a frame. After that the guard answers for the
module: `ViewContent::Failed`, an error or nothing. Only answers that the module waits for
still reach it, or a module that waits for it in turn would wait forever. The core module is reported too, but it
is still called, as nobody could read Output or leave without it.

### Command palette

The palette is a front end over the command registry; modules contribute
nothing for it, except other words to find a command by
(`ActivationContext::command_keywords`). `Platform::palette_commands` lists the entries (a command with
the arguments of a menu item, context menu item, toolbar button, shortcut or
choice, its name, place, shortcut and why it cannot run with those arguments),
and `matching_commands` ranks them for a query with Nucleo and says which
letters of the name match. Both are toolkit-independent, in `crates/platform/src/palette.rs`. A
command that cannot run without arguments declares it with
`CommandDefinition::requires_arguments`.

The core command `workbench.command-palette` asks the front end to open the
palette with `FocusTarget::CommandPalette`. The workbench
(`workbench/palette.rs`) shows the entries in the component library's
`Command` list inside its modal dialog, with the library's own filtering off.
Opening changes no platform state. Choosing an entry closes the dialog, which
returns the keyboard to what had it, and runs the command through
`Platform::execute` on the next frame, so availability, failures and focus
requests behave as from a menu. The trace shows `dialog.opened palette`,
`ui.activate palette.item.<entry>`, `dialog.closed palette` and, for a refused
entry, `palette.refused`.

A module offers a list of the same kind with a view at `ViewLocation::Dialog`
whose content is a `ChooserModel`; Find File is one. The module matches and
ranks the rows. The workbench (`workbench/chooser.rs`) draws them, reports
typed text as `ViewEvent::FilterChanged` and the chosen row as
`ViewEvent::RowActivate`, and closes the list when the module calls
`Shell::close_dialog`. While the rows do not answer the typed text yet, Enter
sends the text itself as `ViewEvent::InputSubmitted`, so that nothing is opened
that the user has not asked for. The `fields` of the model, if it has any, are
controls between the rows and the footer. A change of one is reported as
`ViewEvent::FieldChanged`, and Enter in a text field chooses the highlighted row.

What the user decides about the palette is in `palette_choices.rs`: settings for
its size and place, and the pinned, hidden and recent commands, which the
workbench module saves with the session next to the look of the toolbar. An
entry is remembered by its command and arguments, not by its position.

Limits: the list holds registered commands only, and arguments cannot be typed.

## Module kinds

| Kind | Code | Trust | Distribution today |
|---|---|---|---|
| Bundled | Rust, compiled into the application | full | Built with the application. A third party needs a custom build. |
| Declarative package | none; a `package.toml` with data | none needed | A directory in the packages folder. |
| Process package | any executable | runs with the user's privileges, out of process | A directory with a manifest and an executable. Protocol version 0, experimental. |

Bundled crates are not installable community plugins. The installable route
is packages; see [plugins.md](plugins.md) for both package kinds and the
process protocol.

## Front-end contract

A front end:

- draws `platform.contributions()` (menus, toolbar, dock tabs) and
  `platform.shell()` (documents, active views, status); a command with choices
  (`platform.command_choices`) is drawn as a selector on the toolbar, which
  also lists the commands that change what there is to choose
  (`CommandDefinition::choices_changed_by`), and as a submenu in the menu bar;
  a choice with an `unavailable` reason is marked with it, a toolbar item's
  `icon` names an icon of the front end's catalog, a command's
  `platform.command_description` says what it would do now, and a view at
  `ViewLocation::Dialog` opens in a modal dialog when shown and reports its
  closing with `platform.close_dialog()`;
- asks providers for content with `view_content` and `document_content`;
- reports input as `platform.execute(command, args)` or
  `platform.view_event(target, event)`;
- draws the one or two editor groups of `shell.editor_groups()`, each with
  its tabs and front document, and reports a click on a tab with
  `platform.activate_tab(group, document)`, a click elsewhere in a group with
  `platform.focus_group(group)`, its close button with
  `platform.close_tab(group, document)` and a finished divider drag with
  `platform.set_split_share(share)`; the active document, which commands act
  on and new documents open beside, is the front tab of the group with the
  focus;
- reports each source editor's cursor with `shell.set_cursor`, and sends
  `ViewEvent::Jump` before it moves the cursor on a navigation of its own,
  such as Go to Line;
- calls `platform.pump()` when the inbox waker fires, so background results
  are applied on the UI thread;
- honours `shell.take_focus_request()`, including the request to open the
  command palette, and `shell.quit_requested()`;
- draws the status labels of `contributions().status_entries(shell)`: the icons
  and short texts of a label's `parts` when it has any, with its `text` in the
  hover detail, else the `text`. It shows `shell.status()` for a while after
  `shell.status_revision()` changes, and what failed until the next message, with a
  way to the view `shell.failure_details()`;
- draws the docks the way `shell.layout()` says (size and visibility), with
  the tabs of `shell.docked_views(location)`, and reports a finished resize with
  `platform.set_dock_size(location, size)`, a closed tab with
  `platform.close_view(view)`, and one that the pointer carried to another place
  with `platform.move_view(view, location, before)`. The View commands that hide,
  show and reset the docks and move views run in the platform. The layout
  is saved in the state file with the active views and read back loosely, so an
  outdated or damaged layout gives the default layout and a message, never a
  lost session.
  A module registers a view in the upper or the lower pane of the left dock, in
  the bottom dock or in the right dock. The user can put any view into another
  dock and arrange the tabs of each, which the layout records. A view keeps its
  scroll position and its context there. A dock without tabs is not drawn. A view that is empty until the user asks for
  something is registered as shown on demand
  (`ActivationContext::view_on_demand`): it gets its tab when something shows it
  and keeps it until the user or its module closes it. Window > Panel lists every
  view. What a tool prints is a view at `ViewLocation::Output`, a source of the Output
  pane: it has no tab, `show_view` chooses it and brings the pane to the front.
  `Shell::show_failure` does so for what failed, but leaves a pane in front in which
  the user may be typing. The front end reports the dock with the keyboard, and whether
  what has it there is a list, a tree or read-only text. Such a pane gives way, and the
  keyboard goes to the one in its place, never to the editor. `Shell::view_in_pane` tells the front
  end which view to draw in a pane. The chosen source is saved with the active
  views, and a source that an older layout has in front of a dock is chosen.
  A module adds
  buttons to the front view of a
  dock with `ActivationContext::view_action`; they stand beside its tabs, show
  an icon and are disabled with the reason of their command. After
  `view_action_in_words` they show words, in a line of their own below the tabs,
  which a narrow dock has no room for beside them. A tree whose model
  says what it follows, the
  caret or the active document, keeps its selected node in view as that
  changes and whenever the tree is shown again, and a table stacks
  the cells of its rows when the dock is too narrow for its columns.
  The workbench draws the docks in the component library's resizable panels
  and observes each shown dock as `dock.<location>`. Rows of tabs
  are plain scrolling rows (not the library's `TabBar`, which would replace
  the workbench's tab elements and their semantic ids); the selected tab is
  scrolled into view when the selection changes.

A profile (`ActivationContext::profile` with a `ProfileSpec`) names the views, the
hidden docks and the groups of toolbar buttons of one kind of work. The shell
keeps an `Arrangement` for each: `DockLayout`, front views and shown groups. A
switch puts the current one aside and the other one on screen; open documents and
editor groups stay. With `ProfileSpec::during`, the platform looks after every turn
whether a command is possible, and puts the profile into use for as long as it
is. The state file keeps the arrangements, and a profile that came with some work
is saved as if that had ended. A toolbar button belongs to a group
(`ActivationContext::toolbar_group`, `toolbar_item_in`), which a profile or the
user shows and hides as a whole.

A `TreeNode` says what a row means and leaves the look to the front end: its
`RowKind`, a muted detail beside the label, a mark with a sign and a tone such
as a Git state, the worst problem in it, a check box and buttons. A tree test
reads the same meaning from the node's `display_label`. The workbench draws
every tree in one place (`workbench/render/tree.rs`) with one row height,
colours that say the same everywhere, and buttons that show under the pointer.
A row also shows how it can be used: `previews` tells that one click may show
its document. Only the rows in view are drawn, with GPUI's `list`. The rows
that stay keep their place on the screen when others come and go, and a row
that wraps counts as a low one until it was drawn.

The tree reports `TreePreview` for a click on such a row, `TreeSelect` for a
move with the keys, `TreeActivate` for a double-click and Enter, `TreeToggle`
for a folder and `TreeCheck` for a check box. A press gives the tree the
keyboard, which stays there while files are looked at; opening one gives it to
the editor. `Shell::preview_document` opens a document in the preview tab. The
next preview takes that tab over, unless the document was edited, opened again
to work in it or kept by a double-click on the tab.

The workbench narrows a tree to what the user types in it
(`TreeModel::into_narrowed`). `TreeSearch` tells the provider about it, which
matters only to one that reads rows when their folder opens: Files gives a copy
of its rows to a worker that reads all folders, and takes over those on the way
to a row when the user does something with it. The copy goes with the search.

A provider describes values that the user changes with a `FormModel`: fields
with a name, an explanation and a value, which is a text, a choice, several
choices or a switch. The workbench draws them beside the rows of a tree
(`ViewContent::TreeForm`), and sends `FieldChanged` when the user is done with
one. A provider refuses a value by returning an error; what was typed then stays
in the field with the reason. Values that decide what a list shows stand above
its rows instead (`TreeModel::bar` with a `BarModel`). They take one line where
there is room for it, a switch is a button with an icon, and a text reaches the
provider with every change. Enter goes from there to the rows, and waits for them
while the model says that they are still those of the values before.

A `TreeNode` that is a line of a file has its number and the marked parts
(`CodeLine`). The workbench draws it in the font of the editor, and a part that is
to be replaced struck through with its new text behind it. A line with annotations
is shown whole, on several rows if need be.

Projects supplies a generic kind for rows without a recognized classification,
and Rust supplies the module kind for the source trees it contributes. Find
File supplies a kind for the first cell of its result rows. The icon of a file in
a tree follows its extension. With several projects a line at the left edge of the
active project row remains visible when another row is selected.

Projects, Files and Changes highlight the active document's row. `Follow`
(`plugins/projects/src/window/follow.rs`) keeps that highlight apart from the user's
selection, which alone decides the active project, the build scope and the
worktree that Commit uses, and which alone is saved. Selecting a row shows the
user's selection until a document is activated or another navigation view
comes to the front. `Shell::document_activations` counts activations, so a jump
within the active document is followed too. Each step that decides a language
edit activates the current document again, so that cancelling, a failure and
an edit without a file to go to end with the trees on that document.

The highlight is found again after every platform turn, when a folder has been
read, and when a source-tree provider calls
`ProjectWorkspace::source_trees_changed`. Folders above the file are read one
at a time. A closed target is opened when its provider names the file among its
sources; only then are its module rows read. The Rust provider names a file
that no target compiles for the targets that declare it and turn it off. Until
the row exists nothing is highlighted. The innermost open project around a file
owns it, so equal names in two projects are never confused. The main source of
a dependency has the row nearest to a package, in the workspace from which the
file was reached, and the tree turns to the page of dependencies that lists it.
The Rust provider gives the file behind each module row
(`TargetSourceTree::sources`) and keeps its rows while it reads the modules
again after an edit. Modules past the tree's page limits and files reached
through symbolic links have no row to highlight.
A project that needs attention says so beside its name and points to Project
Health. Git status has its own space at the end of the row, so a shortened
path keeps its status visible. Git rows use the configured generated roots,
including when a file is deleted from disk.

`plugins/projects/src/files.rs` holds the commands for files and folders. New
File and New Folder ask for a name (`Shell::ask_name`) and create the folders
that it leads through. A new file is created by the Editor module, which never
overwrites one. Delete asks first, refuses files with unsaved edits, runs
`gio trash` on a worker and closes the documents of what is gone. Rename leaves the
work to the registered `References` if the file belongs to a module, or else to the
Editor module like Move. What keeps something by path hears of each file and folder
that has moved through `DocumentObserver::files_moved`, whoever moved it and also
when it moves back: the trees keep their open and selected rows that way, Back and
Forward their places, found lines their files and the debugger its breakpoints. Copy
Path
and Open Containing Folder go through `Shell::ask_desktop`, because the
clipboard and the desktop belong to the front end.

## Workbench and test observation

Each drawn control registers a semantic element: a stable id, its role,
label, value, selection and focus, and the bounds layout actually gave it,
clipped to what is visible. Elements register when GPUI paints them into the
scene, and the registry is rebuilt for every frame. They do not register
earlier, in the prepaint: a list that scrolls to one of its items lays them out
twice there and paints only the last layout. A snapshot describes layout state;
by itself it does not prove which pixels were captured. Tests find controls by
id and click their laid-out position, so a click goes through real hit testing.

Automation windows paint a small binary frame marker into the actual GPUI
scene. Screenshot capture decodes that marker, including its complement row, and
requires it to match the snapshot requested immediately before capture. The saved PNG, snapshot and trace (bounded by that frame's trace sequence)
form one checkpoint.
This proves correspondence in the X-server image. It does not claim physical
monitor scan-out, compositor timing or native Wayland coverage.

The workbench also records raw input (`ui.mouse_down`, `ui.key_down`), each
operated control (`ui.activate`) and every command in the trace. A test can
therefore show that an outcome followed from input, in order.

With `--automation-socket`, the demo serves an owner-only Unix socket that
returns the snapshot, the trace and the GPU adapter the window renders with,
and can inject input into GPUI's event dispatch. It cannot run commands or
change state. With `--exit-report`, the demo writes its trace and control
list when it quits normally.

## Projects and build tools

`plugins/projects` owns everything that is the same for every build tool:
Open Folder and Close Project, portable project configuration, the logical Projects tree, the standard actions Build, Run,
Test and Stop, one running task at a time, the source Build of the Output pane with
the task's state, and Problems, which also lists the diagnostics on open documents'
editing sessions, errors first. Selecting a diagnostic shows its place through
the Editor module's `look_at_source`, in a tab that the next one takes over.
Opening a diagnostic or a target uses `open_source`. Problems is a
`ViewContent::TableText`: the list, and beside it (below it in a narrow dock)
everything about the chosen problem. That text comes from the
`DiagnosticDetails` that a tool attaches to each diagnostic when it parses
the report: Cargo keeps rustc's code and its explanation, span labels, child
notes and help with their suggestions, and rendered text; the Language
Servers module keeps the code, its explanation link and the related
locations. The workbench colours the report by the marks compilers print, not
by its language. Each project remembers its choice by severity, message, code
and place rather than by row, so a refresh that reorders rows keeps it, and a
problem that moved is found by the nearest line. Once it is gone, the problem
that took its row is shown. An observer of documents lets the
choice follow a caret that is moved, not one that moves because of typing.
What several tools report about the same line is listed once: an error by its
line alone, because each tool words it in its own way, and a warning by its code.

The same observer hands the problems of tasks and checks to the
`DocumentSession` of each open document, which keeps them apart from those of a
language server. The session moves both with every edit: by the edited range, or
by comparing the lines when several were replaced at once. It leaves out a
tool's problem whose own text was edited or whose suggested change was made,
because only the next run can tell whether it is fixed. All are back where the
tool found them once the text is the one that it read, as after an undo. A
language server answers soon, so its problems stay until then. Problems shows
the places of the session, and a save writes them back to the result, so they
are still right after the editor is closed. The session moves the changes that
the compiler suggests (`Fix`) in the same way. Each carries the lines that the
compiler read, so it is only offered for a file that still has them, and it is
dropped when the text that it replaces is edited. Problems and Code Actions both
apply it to the document in front; one from Problems waits until the editor
shows the file, because the editor can only undo what changes after that. A
finished check of the whole project replaces what the last task found.

A build tool connects to these workflows through a `ProjectProvider`, registered
with the `ProjectRegistry` service:

| Provider method | Cargo |
|---|---|
| `actions()` | shared Build/Run/Test plus Cargo Check, Clippy, Clean, Build Documentation and Test with Coverage |
| `detect(files, directory)` | `Cargo.toml` exists |
| `discovery(directory)` → tool invocation | `cargo metadata --format-version 1 --no-deps` |
| `parse_discovery(files, directory, output)` → `Project` | typed workspace packages, default members, targets and declared dependencies |
| `enrich_discovery(project, invocation, tools)` | optional locked, offline resolve graph, with the same bounds as the discovery |
| `logical_roots(project)` → categorized paths | conventional roots plus workspace manifest and lockfile |
| `availability(project, action, scope)` → enabled or reason | validates the selection without constructing a process |
| `plan(project, request)` → tool invocation | Cargo subcommand, supported scope selectors, build settings and output flags |
| `default_build_configurations(project)` | Debug (dev) and Release (release) |
| `configuration_facts(project, tools)` → facts | custom profiles of the workspace manifest, `rustc --print target-list` |
| `build_settings(project, facts)` → dialog fields | profile, features, all features, no default features, target triple, Cargo arguments |
| `check_build_configuration(project, facts, configuration)` | names checked against metadata and facts |
| `output_reader(files, project)` → output lines, diagnostics and test events | `compiler-message` JSON to located diagnostics, including Clippy lint names; the test harness's text to suites, results and the output of each test |
| `debug_test(scope, test)` → target and arguments, or a reason | the target of the suite with an exact filter; none for documentation tests |
| `produces_documentation(action)` and `documentation_index(project, scope, line)` | Doc opts into the runner's larger limit for stdout records and reads the local HTML index from a matching Cargo `compiler-artifact` record |
| `prepare_coverage(files, project, build, spec)` | Gives the Cargo process a private JSON output path and supplies the reader of that for successful exits |
| `covering_tests(place, asked, stop, tell)` | Builds the tests with coverage and runs each of them by itself, to tell which lines it runs in the package of the file |

#### Test coverage

Projects runs coverage through its normal launch, save and cancellation path.
The Cargo provider pins the workspace toolchain and invokes
`cargo llvm-cov test`, selecting all workspace members for a workspace
run or passing the requested package and target. An active run
configuration supplies its target, environment, working directory and
build settings. Test configurations also supply their harness arguments.
The coverage invocation disables automatic
LLVM tool installation.

The worker reads LLVM's JSON export from a private temporary file. The
Coverage view uses LLVM's file and export line summaries. The worker
projects the exported counted regions onto buffer lines for gutter marks
and navigation. An absent line is unmeasured. The reader bounds the
report at 64 MiB, 10,000 files and 500,000 measured lines, with at most
100,000 per file. It rejects malformed or oversized reports and removes
the private report file after reading, failure or cancellation. Cargo owns
the instrumented build outputs.

Projects publishes a complete report only when the matching task succeeds
and has not been stopped or cleared. A new failure leaves the previous
completed report available. Reports are held per open project in memory.
Projects observes editor revisions during and after measurement, including
open files that workspace symlinks resolve to outside the project. It marks
a changed file stale in the report.

The worker also keeps the text of each measured file, if the file was last
written before the run started. Otherwise nobody knows which text the tools
read, and the file has no marks. `MeasuredLines::in_text` carries the lines to
the text a file has now. A line that differs from the measured text is left
out, so marks and navigation stay right through edits, undo and changes by
other programs. A review gets the same lines with its files, and
`ReviewFile::measured_changes` picks the changed ones.

**Test Changes** and **Test Changes with Coverage** belong to the Git part of
Projects (`git/workbench/affected.rs`), which knows the changed files.
`Project::units_that_run` leads from the files to the packages that hold them
and to all packages that are built with these. A dev-dependency adds the
package that has it but not its users, because only its tests are built with
it. In the same way a file in the folder of a test, an example or a benchmark
only adds its own package. The run then has the scope `Scope::Units`. A file
that the provider reads for the whole project, such as `Cargo.lock`, stands for
every package. `ReviewTests` names the commands of the controls in the review,
so the workbench knows nothing of Cargo.

**Find Changes That No Test Notices** (`git/workbench/trials.rs`,
`git/without.rs`) takes back each change by itself and runs the same tests in a
`Trial` (`TryChanges`). The trial keeps all files that Git knows as they are at the
start, so the user can go on and save. The tests run once with all changes first,
because tests that fail anyway tell nothing. Twice the time that they took, and
one minute more, is the limit for the tests of each later run. When the compiler
finds errors in other changes of the tested code, these are taken back as well and
the tests run again. A test that no longer builds has noticed the change, and so
has one that crashes. Changed files that are in no package of the project have no
tests, and the status bar counts them. `TriedChanges`
holds the results with the two texts that they are for, and
`ReviewFile::tried_changes` finds the same changes in the present text. An edited
change has no result. A module tells with
`share_language` which part of a source its tests can
check, and which files only the tests need. The Rust module leaves out comments,
imports, visibility and tests. Files of other languages are not tried.

The Cargo module also contributes **File > New Project** and
**Project > New Package**. Both share the workbench's submitted-name field
and binary and library actions. New Project hands the selected kind and name
through GPUI's system folder picker. New Package uses the active Cargo
workspace root. The work beside the files checks for an existing direct child and runs
`cargo new` once in the parent. Cargo owns generation and membership updates.
Projects then uses its existing open or reload path, and an opened project always gets a configuration. A fresh workspace model determines whether
the new manifest became a member. Failures report the destination and retain
any output Cargo wrote. Discovery failures after creation identify the
existing workflows for opening or reloading the result.

The Cargo plugin contributes **Add Dependency**, **Remove Dependency** and
**Update Dependencies** to package Dependencies nodes. It uses the shared
input dialog, builds argument vectors for `cargo add`, `cargo remove` and
`cargo update`, and names the selected member manifest explicitly. Add
accepts a registry crate, an optional version requirement and features, and
a normal, dev or build dependency kind. Remove takes the declared key and
kind. Update takes an optional package specification and updates the
workspace lockfile. The plugin uses the project's Cargo toolchain and Cargo's
configuration for source selection and authentication. Path, Git, rename
and target-specific declarations use the manifest editor.

Projects displays the planned command and working directory before starting
the usual task, whose output is under Build in Output. It looks for the manifests beside the files before it asks,
and at approval it checks these, the originating package, the planned invocation and
the editor state again. Unsaved or saving
workspace manifests and lockfiles block the command. An edit reservation
keeps the selected manifest, workspace manifest and lockfile available
to Cargo until the task settles. Cargo owns all writes and error reporting.
Projects uses its existing reload path after success, failure or Stop.

Providers describe invocations and read output. They never touch the UI, and what
reads files or runs a tool gets the files or `Tools` to do it with. The window asks its
`ProjectRegistry` for a provider to name and plan actions, and the works find the same
one by its ID, because the module shares it (`share_provider`). A Maven, Go or Gradle provider implements
the same methods; the scope (project, unit, target) and actions are
not Cargo-specific. Ninja proves this with real `ninja -t targets all`
discovery, Build/Run/Test and its custom `ninja.clean` action. Shared actions
have common IDs. Custom IDs belong to a provider namespace. They contribute
Run menu items and can opt into the project context menu or supply keyboard
bindings.

Check, Clippy and Build Documentation opt into the Build save pipeline.
They use Cargo's default members for a workspace selection and name a
package or individual supported target for narrower selections. The pinned
toolchain checks for Clippy before starting and identifies how to install a
missing component. Clean uses the configured artifact location and
environment across profiles and honors Cargo's dry-run flag. Its narrowest
selector is a package, so a target selection cleans the owning package. Doc restricts generation to
selected crates and supports Cargo's library, binary and example selectors.
The work that runs the tool keeps the first matching generated index. Projects publishes
it for that session only if the current task succeeds without Stop, and
clears it when the next task starts. The Open Generated Documentation
command hands the local index to the GPUI workbench to open through the
system's URL handler.

Build and run configurations are part of the Projects contract. A
`BuildConfiguration` has a name, environment variables and provider-owned
settings; a `RunConfiguration` names a launchable target, its arguments,
working directory and environment, and may pin a build configuration. Build,
Run and Test use the Projects save and admission pipeline. It has the shared file looked
at once more while the links of the sources are checked, and starts nothing if the
configuration in use has changed. It checks the configurations, gives the build configuration and working
directory to `plan` in a `Request`, adds the environment and writes the
configuration name and the command line to the output of the task. Shared
configurations are `[[build]]` and `[[run]]` tables of `.retrowork/project.toml`,
written with `toml_edit` so hand edits and comments stay; a file with errors
leaves the last valid set in effect. The window follows the files of all open projects
with the `ConfigFiles` of the platform: a change counts at once, is written after that,
and is made again in the new text if another program was faster. Active choices and
values of this machine are a TOML file per project in the folder given to
`ProjectsModule::with_local_state`, on the user's own computer. The dialog is a Projects view at
`ViewLocation::Dialog`; the toolbar selectors and Run menu items are commands
with choices. Other modules read the configuration in effect with
`build_configuration_at` and observe changes with `observe_configurations`;
the Rust module restarts rust-analyzer when the options it derives change.
Providers without build settings, such as Ninja, have no configurations.

Projects runs what is at the caret and the marked tests of a file, and a module that
registers `SourceTests` for the file's extension tells which these are. The Rust
module does. It probes `experimental/runnables` for the active document after
the language client synchronizes it. The cache belongs to the document
revision and server analysis cycle. The adapter checks the caret against
the reply's source ranges in the negotiated position encoding and chooses
the innermost range. It translates Cargo package and target selectors into
a Projects scope and retains supported harness arguments. It drops
`--nocapture` to keep test prints and panic diagnostics out of parallel
result lines. Shell commands, package-wide runnables and doctests are outside
this path. For a module, Projects saves the approved files, then lists tests in
the resolved Cargo package and target with the selected configuration.
It selects only names under the fully qualified module path and runs exact
matches in bounded batches. A single task owns the listing and all batches,
streams their results into Test Results, and stops queued batches on cancellation.
The same target and configuration apply throughout. A rerun of failed
tests can select exact names across batches in that target and uses the
same invocation bounds.

Projects retains the last Build, Run or Test that got as far as its tool,
including the folder of its project, target scope, executable arguments, chosen
tests, effective configuration, working directory and environment. The saved
session keeps it over a restart. Rerun Last starts it without a question and shows
that project's results, keeping the editor tab and configuration selections.
Replay uses the captured settings and current project metadata. A launch that is
cancelled or refused leaves the previous one available. A closed project, removed
scope or invalid tool setting prevents replay. What was debugged last is kept
apart, and only in memory. A program run at the cursor
shows its output under Build in Output, and the project keeps the previous test run
for the two test-specific rerun commands.

`testing.rs` keeps the last test run of each project. It reads the provider's
test events, which also have what each test printed. Test Results is a `ViewContent::TreeText`: rows for the
run, its suites and the tests of the open suites, and beside them the lines of
the selected test, or the whole output of the task when these are empty for a
failure or no test is selected. Suites sort their tests once for each change
of a result. To open a test without a known place, Projects asks the
`Language` of the suite's main file for its declaration (`FindTest`). Rust answers by
reading the modules that the test's name leads through, beside the files and with the
texts that are not saved yet.

The current session is separate from pending discovery. Its tree stays visible
while another directory is discovered; actions wait for discovery to finish.
Only one folder is opened at a time, and only what is found in it can add or select a
project session. Each project retains its
selection, output, diagnostics and task ownership. Stop cancels discovery or
the running action. Tree selection is validated into a typed scope; stale
IDs are rejected without falling back to a project-wide action. Units and
targets have provider-owned identities; target source paths are optional.
Discovery rejects duplicate or empty IDs. These identities do not yet define
refresh reconciliation or session restoration across restarts.

All of this runs beside the files. `OpenFolder` looks at a folder and runs the tool that
describes it, with bounds for size and time. `WatchProject` tells which kind of input has
changed, and `ReadProject` reads the project again after that. `RunTool` runs the tool of
an action; the provider interprets the output there, and the results reach the window in
batches. The window keeps the results of the last task until the next tool runs, and a
tool that cannot start leaves them.
Availability is a cheap, side-effect-free provider query. Invocation planning
runs only when executing an action and validates the scope again.

### Files as documents

A `DocumentFile` is a UTF-8 text of at most 4 MiB with the state of its file: identity,
size, time, permissions and a digest. All but the text is its `Baseline`, which is what
a save needs besides the new text. What is too large or has another encoding is read as
a `FileView` of up to 64 MiB: a text that is shown without an editing session, so
nothing can save, analyse or follow it. The works in the editor's `works.rs` do all that
touches files: they read, look, save and move.

A tab appears at once under the path that was asked for. One question then finds the
file and reads it. Its answer has the path without links, by which the document is known
from then on (`Shell::file_found`). If another tab has this file already, the new one
gives way to it. So each file is one document: links, `.`, `..` and relative spellings
share one text, dirty state and undo history. Hard links, bind mounts and names that
differ only in case are not recognized; each stays a separate document. A path that is
not valid UTF-8 is refused. The reader fails if a link has come to the path that it
found, so a tab never edits another file than its own. Callers that have checked a file
open it with `Shell::open_document_at_checked_path`, which refuses a path that leads
elsewhere by now.

A tab whose file cannot be read stays, says why and has the button Try Again. Its file
is followed too, so the text appears by itself once the file is there or has changed,
but not if the path is a link by then. Opening the file once more reads it again in the
same tab. Requests to open can carry a view event, so navigation from a list of problems
reaches its document even before that is read. The editor takes the keyboard when the tab
appears, not when the text arrives: what the user went to in the meantime keeps it. Each
open document has a `DocumentId` that is never used again. Answers name it, so what was
asked for one tab cannot reach another one.

A document has one thing at a time that must end before the next: a save, a reload, a
question to the user. It says so when it is asked for more. An answer to a tab that was
closed goes nowhere.

Edits of a tab from a former session record that their resource is the key of a
document. If the path leads to another file by now, or cannot be opened, the text is not
restored but kept, so edits to one file are never applied to another. A dialog offers to
save each such text to a new file. Cancelling, a path that is taken or a write that
fails leave the text stored. Texts without the marker hold the spelling that was typed
and follow the document that received them.

A save hands a copy of the text to `SaveSource`, which writes a temporary file beside
the target with the owner, permissions, access lists and extended attributes of the old
one, syncs it, checks that the target is still what was read, and renames it. Properties
that a file system does not support are left out; other errors end the save before
anything is replaced. Saves of one file never run at the same time in this program: they
are told apart by the identity of the folder and the name. Another program can still
write between the check and the rename. Ordinary Save refuses files with several hard
links.

Save As first looks at the path (`document_file::Destination`). A new file is created
exclusively, with the rights that any new file of the user gets, so one that was created
meanwhile stays intact; a write that fails can leave a part of it. An existing regular
file that can be written gives a `Replacement` with its metadata and, if it can be read,
a digest of its contents. After the user has agreed, the file is replaced only if it is
still the same. Links, folders, special files and read-only files are refused, and so
are files of other tabs: the shell knows the paths and identities of all open files, and
`FindAlias` checks the other paths by which they were opened. The path is reserved while
it is written, and the tab changes its name once the write has succeeded.

`Shell::confirm_then` asks a `Question` about a document and delivers an event
only if the user agrees; one question awaits an answer at a time, and the
receiver checks again whatever the question was about. Discarding edits uses the
same mechanism, bound in addition to the document's edit revision, and a newer
discard question replaces an unanswered one. The workbench draws every question
with one dialog of the component library, in which Escape and Enter refuse.

Reload from Disk reads the file again. `Shell::discard_then` keeps the event behind a
question if there are unsaved edits, bound to the document and its revision. The answer
is taken over only if the text is still the one from before. A reload that fails keeps
the text and its undo history. The editor takes the new text as one edit, from the first
line that differs to the last one, so that the caret, the scroll position and the undo
history stay.

`WatchFiles` tells the editor when an open file may have changed. It then asks for a
look with the digest of the saved text, so an unchanged file sends no text back.

### Edits across files

A `WorkspaceEdit` changes all of its files and open documents or none of them. Renames,
code actions, replacements in a project and moved modules use it. It belongs to the
platform and knows no window.

- **The plan.** `CaptureFiles` reads the files as they are. With that and the open
  documents, `Target` and `Change` say what each file has before and after, and the
  preview shows it.
- **The start.** `WorkspaceEdit::carry_out` checks in the window that the documents are
  still the same and that nobody else saves them. It then reserves the files: until the
  end nobody can open, edit or save them, and no other edit can start.
- **The files.** One work, `EditFiles`, does the rest beside them. It checks that they
  are what the plan has read, by text, identity and folder. `How::leaves_out` goes on
  without those that are not. It writes the journal, makes missing folders and changes
  one file after the other. Each change is one rename: a new text is prepared in a
  folder beside its file, and a removed file first moves there. At last it looks at all
  files again.
- **The end.** The window checks the documents once more, asks whoever started the edit
  whether it is still wanted, and says that it is final. The journal gets its mark, the
  documents get their texts in one turn, and the state and unsaved texts are saved.
  Until then the window saves neither, so what it keeps never has half of an edit.
- **When something fails.** A write that fails, a file that another program has changed,
  or a window that closes ends the edit, and the same steps go back. What another
  program has written stays as it is, also when that was a file that the edit was
  removing. A file that cannot be put back is named, and the next start tries it again.
  Another program that has written the very same text is no conflict.
- **The journal** (`EditJournals`) is a folder in the state directory that only the user
  can read. It has the texts and properties from before, the changes that are about to
  happen, and the mark. All of it is synced before the change that it is about.
  `recover` runs before any other work of a place: it takes back an edit without its
  mark, and cleans up after one that has it. A session without a state directory keeps
  the journal among the temporary files. It can then take back what fails, but nothing
  after a crash.
- **Unsaved texts.** The journal also has the unsaved texts of the open documents as the
  edit leaves them. After a crash `RecoveredEdits` hands them to the window, which
  offers them like others and has the journal removed once they are in its own recovery
  file.

Undo makes the same edit in the other direction, with all checks. An open document keeps
its live text when its file moves, and its tab gets the new path. Removing a file leaves
its text in a tab without a file, from which it can be saved again. Undoing a creation
closes the tab of the new file if it has nothing else.

Empty folders that an edit leaves are removed at the end. An edit has at most 1,024
files, and at most eight journals wait for the window.

## Source editing

`plugins/editor` (module `retrowork.editor`) owns source documents and needs no other
module; an application can bundle it without Projects. Its public interface is the
`projects.source` document kind, whose resource is a file path, the Save, Save As, Save
All and Reload from Disk commands, Back and Forward, and `open_source`, which opens a
file at a line. The kind and command IDs keep their `projects.` values from when editing
was part of Projects: saved tabs and recovery drafts store the kind, and contributed
menu items and key bindings name the commands. Other modules depend on the module ID and
call `open_source`; the document and its works stay private. The editing session, file
access and recovery records it builds on are the platform's `DocumentSession`,
`DocumentFile` and recovery store, which the workbench editor shares.

The editor registers `editor.font-family`, `editor.font-size`, `editor.tab-width`,
`editor.insert-spaces`, `editor.soft-wrap`, `editor.show-whitespace`,
`editor.indent-guides`, `editor.breadcrumbs` and `editor.continue-comments`. Each source
document reports them in `SourceModel::style`, a `SourceStyle` of font family, font
size, an `Indentation` (width, tabs or spaces, and its `IndentationOrigin`), wrapping,
marks and the line above the text. Its commands Source Text, Code Folds and Add Caret
each offer their variants as choices. The first writes the settings; the other two ask
the front end with a `LineCommand`, because folds and carets live in the editor. The
language-server plugin asks for `textDocument/foldingRange` after each edit of the source
in front and gives the ranges to `DocumentSession::set_folding_ranges`; `sources/folds.rs`
offers them to the editor, or those of the grammar with one range for each block of
comments, and folds again what the component opened beside an edit. Reading
the settings on each request makes a saved settings file reach open documents without a
restart. The indentation of a file is decided part by part (width, tabs) by the first
of: the settings of the formatter of its language, found in the file's folder or above it
(`share_formatter_settings`; the Rust module reads `tab_spaces` and `hard_tabs` of
`rustfmt.toml` or `.rustfmt.toml`), the `.editorconfig` files that apply
(read with `ec4rs`; `indent_style`, `indent_size`, `tab_width`, including `indent_size =
tab`), the convention of the file's language, such as tabs in a makefile, and the
settings. Widths outside 1 to 16 are ignored or shortened. These files are read together
with the source, those of all formatters, because only the window knows the language.
Each is opened without blocking and must be a regular file of at most
64 KiB, otherwise it is ignored with a warning in the Output and skipped (the lookup
goes on to the alternate name and the folders above); RetroWork does the bounded lookup
and ec4rs parses the text. They are read when a document loads or reloads, when its path
changes, and when any `.editorconfig` or file with settings of a formatter is saved in the
editor; the result is cached between. A change made by another program to one of those
files is not noticed until the document loads again. A file that cannot be parsed is
reported once in the Output and the next source applies.

The same files decide about the ends of lines (`line_ends.rs`). `SourceDocument`
cleans them in the snapshot that a save writes, before a formatter gets the text,
and gives the result to the session as a replacement. A save for a launch skips
both, so the index gets the very text that the user checked in a review.

The workbench hands the indentation to the editor widget with `set_tab_size`,
so the widget's own Tab and automatic indent insert it, and the font to its
text style. The status line shows `Spaces: N (origin)` or `Tabs: N (origin)`.

### Gutter marks

Bundled Rust modules can use `CommandContext::set_gutter_mark` and
`remove_gutter_mark` with a document ID, its current revision, a one-based
line and a plugin-defined kind. A mark also carries a short description.
Ownership follows the command or completion's module. A module can clear
its own marks, including hidden ones, with `clear_gutter_marks`. The platform
rejects stale revisions and limits each editable document to 256 marks.
Coverage, comments and the marks beside tests use `set_gutter_snapshot` for separately
bounded sets of annotations tied to one source revision. A module can have several, each
with a name. An edit or reload discards the
snapshot, and Projects sets the next one before the edit is drawn. This lets
coverage and edit-tracking marks coexist in the same strip.

`ActivationContext::on_gutter_click` subscribes to primary clicks in the
strip, including unmarked rows. The platform checks the active document,
line and revision before delivering the event in module ID order. Marks on
the same line share one indicator, and its tooltip lists their descriptions.

Each mark has a shape. A `Bar` and a `Gap` are painted by the editor itself in
its decoration strip beside the text, and move with the text while it is
edited, before a plugin answers. They are repeated along the scroll bar. A
`Shade` tints the line number, so that coverage and changes are both seen. A `Disc`
and an `Arrow` stand left of the line numbers, in a column that is always there,
so that showing a sign or a button never moves the text. A `RuledDisc` is a disc
with two lines in it. The line of an `Arrow` has a band. An `Icon` is a button in
the same column. Of several marks with the same shape on a line, the one with the
most important tone is drawn, and a sign hides an icon.

Modules contribute commands for the marks of a kind to the menu
`MenuContext::Gutter(kind)`. A click on a bar, a gap or an icon passes the
clicked place to the command, as a `GutterClick`; if the menu has several
commands, it opens first. A click elsewhere left of the bars goes to the
handlers registered with `on_gutter_click`, which put breakpoints there. A
right-click there opens the menu of the line's mark, first the one of a disc.

The editing session tracks byte positions through typing and undo so marks
can return to their original lines after a join is undone. The document
keeps affected positions for up to 1,000 edit groups, including undoable tool
replacements. Adjacent same-line insertions and adjacent Backspace or Delete
changes share a group, up to 1,000 changes. Edits share identical position
snapshots. To bound memory, the document also drops the oldest groups when
it would exceed 256,000 saved positions. An inverse edit restores the
positions from the latest record. A reload resets the history. Whole lines
that disappear hide their marks, including an empty line joined to the text
above it. A marked empty line keeps its mark when text is typed on it and when
whole lines above it are inserted or deleted. Both sides of the deletion gap
track edits.
Matching lines added to the gap or returned by a replacement can restore
hidden marks and their columns.
Each returning line restores marks from one original row, including marks
from multiple plugins on that row. When identical deleted lines return in
stages, the gap retains returning rows and the marks stay hidden until every
removed copy is back, because one copy cannot show which occurrence it is.
Related changed regions share the same occurrence count, including earlier
rows with no marks. Restoring by matching text is a best effort for text
that returns by typing, pasting or reload. Only undo restores exact positions.
Whole-line replacements and reload align lines. An unambiguous moved line
keeps its mark, and remaining lines can be paired by position within a
changed region. Alignment work is bounded for large replacements. Marks
sharing a search range use one scan, which retains only the requested
occurrences and enough matches to decide uniqueness.
The platform discards the marks when a tab closes or modules shut down.
Marks live in memory for the open document.

### Tinted lines

`CommandContext::set_line_tints` sets lines of a source document apart from
the others: with a light background in one of the tones of the platform, and a
mark in the middle lane of the scroll bar. A tint can be strong, for the lines
that the user is at. A module replaces all its tints of a document at once and
names the revision of the text they are for. An edit makes them out of date,
so they never show on other lines, and the module gives new ones in the same
turn. Tints work wherever the document is drawn, also in the review and in
sources that cannot be edited.

### Counts for files

`CommandContext::set_file_counts` tells how many things of one kind, such as open
comments, files have. A module replaces all its counts at once and names the files by
their paths. The headers of a review and the list of changes show the counts beside
the names, so neither has to know the module. In the review, a click on a count runs
its command with the path of the file.

### Navigation history

There is one path for jumps. `open_source` delivers `ViewEvent::Jump(point)`
to the target document, and every jump in the bundled modules (definition,
references, symbols, Problems, test results, Find File and the Projects tree)
calls it; Go to Line in the workbench sends the same event. A document records
the place left when it receives the event, so no feature records anything
itself. A jump whose place is not known yet, such as a definition in a closed
file, uses `open_source_file`, which records the departure without moving, and
then `reveal_source`, which moves without recording.

The editor module owns the history (`plugins/editor/src/window/history.rs`). As a
`DocumentObserver` it remembers the last source document that was active, which
is the place a jump leaves even when a file search is in front. The front end
reports each source's cursor with `Shell::set_cursor`. A jump to another file,
or more than ten lines away in the same one, adds the place left and drops the
places ahead. Back and Forward move with `ViewEvent::Reveal`, which records
nothing, and keep the current place for the way back. Looking at a place
(`look_at_source`, `ViewEvent::Look`) shows it in the preview tab. A row of looks
is one jump: the first one adds the place left, and Back returns there from the
last. Each direction holds 50
places. A place is a file path with a line and column: it does not follow
edits, and the editor component clamps it to the end of the line or of the
text. The file of a place is checked to be readable before it is shown; a
place whose file is not is dropped with a message, and a tab still showing
that file stays open. The editor adds the Go menu, to which the
Language Servers module adds its commands.

### Find, Replace and Go to Line

The editor contributes the Edit menu and the commands `editor.find`,
`editor.replace` and, in the Go menu, `editor.go-to-line`, bound to Ctrl+F,
Ctrl+H and Ctrl+G. A command only checks that the active document is a source
(for Replace, one with an editing session) and queues a `FocusTarget`; the
workbench shows the bar of that document's editor (`workbench/find.rs`) and
focuses its field. The bar holds the query, replacement and line fields, the
options and the matches. The workbench keeps the last search for all bars, and
the 50 searches before it that Up and Down in the field bring back.
`editor.find-next` and `editor.find-previous` (F3 and Shift+F3) are the line
commands `FindNext` and `FindPrevious`, which go on with the last one while
the bar is closed too.

The bar has a known height, so the workbench scrolls the text by as much when
the bar opens, grows or closes, and the lines stay where they are on the
screen. Only the line with the caret is never scrolled out of view for that.
In a review, where the bar belongs to one of the files, the whole review
scrolls.

Selected text that goes over several lines can be searched alone. The bar
keeps it as a range decoration of the editor, which moves it with every edit,
and searches the part of the text that this covers.

`SearchOptions`, `Pattern` and `locate` in `platform::text_search` are the
toolkit-independent part: they compile a query with the engine of the `regex`
crate, list at most 100,000 non-empty matches in a part of a text, expand a
replacement (refusing a Replace or Replace All result over 4 MiB; a capture is
not copied past the limit), and read and check `line` or `line:column`. What
stands around the searched part still counts: a line that starts before it
does not start in it, and neither does a word. The bar shows the matches with
range decorations and scroll bar marks of the editor component. It leaves the
component's own search and its panel off (`searchable(false)`), so the
shortcuts reach the commands. Replacement always goes through the editor's
edit methods, whose edit event reaches the document session like typing, so
there is no second route to the text and undo is the editor's. Replace All
puts the new text in with `workbench/sources/exchange.rs`, as the text of a
tool is: one edit covers the lines from the first to the last that differ, the
caret stays at its text and what is on the screen stays in its place.

### Lists of found lines

Find References and Find in Projects list the same thing: files with the lines in
which something was found. `plugins/editor/src/window/found.rs` has that list for every
module. A module gets a `FoundList` from the service `FoundLists`, fills it with
`FoundFile`s and shows its `rows()` in a tree of its own. The list answers the
events of the rows.

A `FoundLine` has the text of the line and the marked parts, so the list needs no
file any more to be shown. For an open document it also has the text in which the
line was found (`SeenText`). As a `DocumentObserver` the list compares that with
the new text after each edit. `changes::MovedRows` tells for every line where it
went, and the list looks for what was found in the lines that changed, the nearest
first. The comments on code find their lines with the same type. A line whose
match is gone stays in the list and says so. In a file that was not open, the line
is looked for by its text when the file opens, and a place that was already shown
is corrected. So a result always leads somewhere, and nothing has to be refused
because a file changed.

Selecting a row looks at its place, activating it goes there. Next and Previous
Result walk through the list that was filled or used last. `FoundLists::jump` goes
to a single place in the same way, for a definition in a file that has yet to be
read.

### Text search in projects

`plugins/file-finder/src/window/project_search.rs` contributes the Search view: a tree
with a bar and a `FoundList`. Every change of the bar starts a search. This happens
beside the files, in the work `SearchTexts`. It is told the options, the projects and
which documents are open, with those texts that it does not have yet. It waits until
nothing changed for 80 ms and then does the latest search; an earlier one that still
goes on ends. Updates name the number of their search, and only those of the latest are
listed. The old lines stay until the first update comes: at the end of a short search,
and every 250 ms in a longer one, which can then be stopped.

`scan.rs` goes through one project after the other, and four threads search the files
that it comes to. It reads files through the editor's checked UTF-8 reader and takes the
text of open documents in place of theirs. A path in several projects belongs to
the deepest root. The names, folders and paths that limit a search become one
`ignore` override per search. A search ends at 1,000 lines. No index is stored.

The provider compares the projects that were searched with those that it would
search now after every platform turn, and searches again when they differ and the
view is shown. So a list never has lines of a closed project.

For a replacement the work also expands the template at every match, from the
same captures, and keeps the text of the file, the parts to replace and the
identity of the file on the disk. The window gets that only when the user replaces, and
without the lines that are not checked. For an open document the provider remembers the
document, its revision and its saved state. Each part is shown in its line, so the
list is the preview, and the check boxes belong to the list.

`replace.rs` makes a [`WorkspaceEdit`](#edits-across-files) of the checked lines. Files
that cannot be written or are not what was searched are left out before the first one
changes, and named in Output. One successful replacement is kept in memory for Undo,
which checks all of its files and documents first. The list then turns into the lines as
they are now. After a failure, or when nothing was left to replace, the provider
searches again, so the list is about the files as they are.

### Line commands and bracket matching

The editor contributes seven line commands to the Edit menu. A command checks
that the active source accepts edits (Toggle Comment also that the language's
line-comment token is known, `//` for Rust) and queues a
`platform::LineCommand` on the shell (`Shell::request_line_command`), the way
find queues a `FocusTarget`. After the command, the workbench takes the request
(`workbench/lines.rs`), focuses the active source's editor and either sends the
editor component's own action, such as `Indent`, `Cut`, `Undo` or `SelectAll`,
or reads the text and selection, asks `LineEdit::apply`
(`platform::line_edit`) for one `TextChange`, and applies it with the
editor's `replace`, so the document
session sees the edit as typing and the editor's history holds one step. The
selection is set again afterwards with its direction.

`platform::brackets::matching_bracket` finds the bracket pair at the cursor. The
`SourceLanguage` tells it which comments and quoted texts are not code. The workbench
(`sources.rs`) calls it when the cursor or the text
changes, draws the pair with a range decoration of the editor and publishes it
as the `doc.brackets` element. Auto-closing, stepping over a closer and
indentation on Enter are the component's; the workbench only sets Rust's pairs
(`configure_languages`), leaving out the single quote.

Module key bindings are bound in the `Workbench` key context and, so that they
take precedence over the editor component's own keys, also in the code editor's
`Input && mode == editor` context.

Key bindings may share a chord. The workbench runs the binding's command when
it is available and otherwise lets the key go on to another binding of the same
chord whose command is (`Workbench::yields_chord`); Ctrl+F is Find in a source
and Focus Filter in a log.

## Comments on code

`plugins/comments` keeps the comments and knows nothing of the front end. Its
view model is native, and `plugins/comments-view` draws it. A comment is a
*thread*: a path in the repository, the lines it is about, what was said by
whom, and whether the matter is settled. An author is the user or a program
with a name.

**Where threads are kept.** The state directory has a folder `comments`, in it
a folder for each repository, and in that a JSON file for each thread. The
name of a repository's folder comes from the path of its main worktree, so all
worktrees share it. Files outside a repository belong to the open project
around them, or to their folder. The work `KeepThreads` has them on the computer of
the user, also when the code is on another one. For each change it reads the
file again, applies the change to what is there now and replaces the file, so
two windows and other programs do not lose each other's remarks. The folders are
watched, and changes made elsewhere show up at once. A file that cannot be
read, or that a newer version wrote, is named in the view and left as it is.

**How a comment stays at its lines.** In an open document the module compares
the text before and after each edit and moves the rows of the comments along.
Only the rows that differ are compared. Lines typed inside a commented range
belong to it, and lines right above and below do not. When all lines of a
comment are deleted, it waits for them to come back, by undo or where they are
pasted.

A thread remembers its lines when their file is saved: their text, five lines
on each side, and the first line of each block around them. By these it is
found in a text that it was not followed in, such as a file that is opened, or
one that another program changed. Equal lines win, and of several the ones
with the same surroundings. Indentation does not count. Otherwise the most
similar lines are taken if they are similar enough. Short lines, such as a
closing bracket, are only found among the lines around them. On the history of
three open-source projects, over half a year and a year, this found unchanged
lines always, or in 99% of the cases if they are very short. It put comments on
edited lines in the right place in 82% of the cases, in a wrong one in 7%, and
in none in the rest. A comment whose lines were deleted in the editor only
returns with the same lines.

Opening a file never changes a thread. The code that a thread was started on
is always kept, and the view shows it when the file has other code now.

When RetroWork renames or moves a file or a folder, the threads on it get the new
path, also those of closed files. If another program does that, they keep the old
one until the user moves them.

**What is not kept.** Text that was not submitted is in the session, with its
thread if that has no remark yet. A thread is written with its first remark,
and its file is deleted with the last one.

**What a remark can do.** Remarks can come from other programs. They are drawn
as Markdown that loads nothing, and a link does something only when the user
follows it: it opens a file of the worktree in the editor, or a web address in
the browser.

**Questions.** `ask.rs` turns the last remark of a thread into a question to the
assistant. It has the commented lines with 200 lines on each side as they are in
the editor, everything that was said in the thread, and up to 20 other open
comments on the file. The assistant may read the worktree, and the card tells
which file it reads. Its answer is added like a remark of another program, with
the model as the author, and the caret and the keyboard stay where they are. A
question ends with its thread, with Stop, or with the session, and what went
wrong is said in the card.

**What a review looks for.** The dialog that starts a review has a field for the
topics (`topic.rs`) and one for the user's own words. `aim.rs` keeps both in the
session: the topics for all reviews, the words for each repository, whose worktrees
share them. The question names only the chosen topics, and an answer about another
one is dropped. It also has what the open projects' tasks and the language servers
report on the files (`ProjectWorkspace::reported_on`), so that the assistant does not
say it again. It asks for the most important remarks first, and the first 20 on each
file are kept.

The result tells the model, the files and lines that were sent, the topics, and what
was left out. It counts the earlier remarks that the question told. A review without
them is one click away. It uses the same topics and words.

**Remarks on changes.** `review.rs` does the same for the changes of the review
in front, whoever made its model. The question has the changed lines with ten
lines on each side, numbered as they are now, also those that are not saved yet.
It also has the comments on these files and what the assistant said about others,
settled or not, so that nothing is said twice. The answer is a list of files,
lines and texts. Each becomes a thread at these lines, in the repository of the
review, wherever the user is by then. A remark can be about a file without
changes, such as a caller that was forgotten, and about one that is gone or
missing. One about a file outside the worktree goes to the output, and the status
bar says so. Changes of more than 256 KB are refused.
Of a file that the review cannot show as text, such as an image, or that has no
changed lines, the question has only the name. The result does not count it as read
and says why. If there is no other file, nothing is sent.
A file that Git could not merge is compared as the review shows it, with
`compare_merged`. Both the counts and what was left out come from the function that
writes the file into the question.

**Remarks on code.** The user can also have code reviewed that did not change.
`code.rs` lists the files of the open project with code, with the question
`ListCode`: only those with an ending from a fixed list, because others
can hold secrets, and none that Git ignores, that are hidden or generated, or that
belong to a dependency or to a repository inside of the project. The dialog
offers what is around the user first. A folder and the file beside it that has its
name, such as `git/` and `git.rs`, are one module.

The files go to the assistant in the order of their paths, about 100 KB for each
question and three questions at a time. A part is read when its turn comes, from
the editors if they have changes that are not saved. When a question fails, no
further ones are put. The parts that have no answer wait until the user asks again or
stops the review. What was found so far stays. A review can take minutes, so its result stays above the list until the
user puts it away.

**Critical remarks.** A remark of the assistant can be marked as critical. The
instructions reserve that for certain mistakes that destroy data, open a security
hole or make the program crash or hang in ordinary use. Such comments have the
colour of errors until they are settled, and their files come first.

A comment can have up to 500 lines, and its file up to 4 MiB.

## The assistant

`plugins/assistant` is the only module that talks to a language model. Another
module describes a kind of question as a `Topic`: what the model is to do, the
JSON schema of the answer, and which of the models that the user chose is wanted.
`Assistant::listen` gets a model ready for one question, and `Listener::ask` asks
it. Dropping the listener withdraws the question. The answer arrives on the thread
of the window, with the services of the module that asked. The settings of the module
apply to the user only, so a project cannot choose who gets the code.

**Records.** `window/records.rs` has the last 200 requests of the session for the source
Assistant of the Output pane and for the icon in the status bar. `Listener` tells it when
a question is sent and what came of it, so no module can ask without that. A module only
names the `purpose` in its topic. Dropping a listener counts as stopped, and
`Listener::give_up` as a failure, for a module that waits no longer. Requests are listed in
the order in which they began. Those before the first one that still runs do not change any
more and are in a `TextLog`; the others are the `unfinished` lines of the view. The command
`assistant.show-requests` goes to the last failure that the user has not seen. The mark of
a failure goes away when the view hears `ViewEvent::LineSeen` for its error. The command
`assistant.stop` ends all talks. Whoever asked hears `Heard::Stopped` and does what its own
button for that does.

The talk with a model is the work `AskModel`. It is always on the computer of the user,
because the user has a login there and need not trust another one with it. Its `Line`
runs the programs that reach the model, one at a time, and ends them when the question
is withdrawn. There are three kinds:

- `claude.rs` runs `claude`, which waits for the question.
- `codex.rs` runs `codex` in an empty folder, without its shell, network or access
  to files.
- `server.rs` talks to a server with OpenAI's interface for chats, with one `curl`
  for each request. Its model uses tools as long as it wants, and only the last
  request asks for the form of the answer, because many servers refuse both at once.
  A quick question asks the model not to think first. Some servers cut a question
  that is too long without saying so. The number of tokens that they read shows it.

**Files.** A topic can name a folder that the model may read. Claude has its own
tools for reading and searching, limited to that folder. For the others, `files.rs`
has such tools. The files can be on another computer than the talk. So the talk tells
the window which tool the model uses, the window has the work `UseTool` do it beside the
files, and what that says goes back the same way. The server gets it as a message. Codex
wants a program for its tools that speaks the Model Context Protocol. It starts RetroWork
with `--serve-project-files`, which `main` looks for before anything else. That second
RetroWork only passes the messages on, through a socket in a folder that nobody else can
open, to `serve.rs` in the talk.

**Hidden files.** Nobody gets one unless the user lists its path in the settings,
because files such as `.env` hold secrets. `hidden.rs` has this rule once, in two
forms: as `Assistant::may_see`, and as patterns that close the other hidden files to
Claude's tools, whose searches would return them too. A module asks `may_see` before
it puts anything from a file into a question.

## Suggestions while writing

`plugins/suggestions` has a pane with two parts, and makes the comments that come by
themselves.

**What is missing.** `needs.rs` follows the caret while the pane is on screen.
When the caret rests, it parses the file and looks for the innermost code around
the caret that can lack parts: a struct's definition or value, a `match` or an
`impl`. A syntax tree has only words for what a macro gets, so the name of a macro
around the caret is blank when the file is parsed: `vec![Crate { … }]` is an array
then. For a value it asks the language server at the place right behind the
opening brace: the completions there are the missing fields, the documentation
comes from resolving them, and the edit of the action "Fill struct fields" tells
what each can get. The missing arms and items come from the edits of the actions
that add them. The server is asked again only when a part was taken out, because
one that was added is just left out of the list. For a definition, the fields in
use come from the diagnostics of open documents.

A model is asked once for each struct, after a pause of a second. A definition is
known by its file, name and documentation, and a value by its place. The answers
are kept for the session. What is no Rust is dropped. A field goes into the text
as one edit that Undo takes back, and `DocumentSession::replace_selecting` lets
the editor select its value.

**What is there already.** A function is new if it had no body when the user came to
its file. While the caret is in one, `reuse.rs` has the work `FindAlike` look for
functions of the project that are like it. `known.rs` reads the Rust files for that, without
tests, hidden files and what Git ignores, and after the first time only those that
changed. Open files count as they are in the editor: `UnsavedTexts` has the texts that
are not saved, and the work gets those that it does not have. Two functions are alike if the
same words are in their names, types and documentation, and a word counts the more
the fewer functions have it. Without a model, up to three are shown that are much
alike. A model gets the 20 best once the signature stays as it is for a second and
the body is open, and picks those that do the same, or names one of the standard
library. It is asked again when the signature changes, at most three times for a
function. What the body calls already is not shown.

**Comments that come by themselves.** `remarks.rs` knows each function of the open Rust
files by its path in the file and by a digest of its words and signs, so another format is
no change. A function that the user typed in is read when the caret has been elsewhere for
two seconds, or when the file stays as it is for five after it was saved. What a rename, a
formatter or another program changed is the new state to compare with, and nothing is
asked. Tests, functions of a few words, and code that is no Rust yet or has errors are left
out, and nothing is read before its file is saved.

Reading a function has three steps, and each needs the one before it:

1. `ProjectWorkspace::lint` has the tools of the language look at the file. For Rust that is
   Clippy on the package of the file, with `clippy::all`, `clippy::pedantic` and
   `clippy::nursery` forced on beside the settings of the project. The findings go only to
   whoever asked, not to Problems. The checks after a save go first: they stop such a run,
   which starts again after them. The answer has the text of the file as Clippy read it, and
   the findings are looked up in that text, because the user goes on typing meanwhile. If
   the package does not compile or leaves the file out, or if Clippy had another version of
   the function, that waits for the next save.
2. The first model gets the function with the code around it and the topics of the chosen
   step, and makes remarks.
3. The second model gets these remarks, the findings on the lines of the function, and the
   comments that the user dismissed last. It confirms what is true, happens in ordinary
   use, makes the code clearly better and is reported by no tool. For a remark that the
   first model calls critical, it may read the project.

If the function has changed meanwhile, the answer is dropped. Of what is confirmed, the
most important remark becomes a comment. A function with such a comment is not read again
while that is open. When the user changes the function, the second model tells whether the
comment still holds, and if not, `Comments::outdate` resolves it. Comments knows which ones
are unread and dismissed and keeps that with them. While five are unread, nothing is read.
After a question without an answer, there are none for five minutes.

The command Have Assistant Check Function goes the same way. It is refused where the tools
cannot look, and a function that is not saved waits for the save. So no remark becomes a
comment without the findings on the very function that the model has read.

A module for another language implements `Lints` and adds it with
`ProjectWorkspace::register_lints`. Where nobody can look, for example because the
project may not run its code, there are no comments by themselves, and the pane says why.

## Tests that a model writes

`plugins/test-writer` asks the assistant for tests of the outermost function
around the caret. The assistant may read the project. A test is used only if it
is Rust with nothing but functions, one of them a test. `test_code.rs` puts tests
into the text of the file: into its last test module or a new one, with those of
the imports that they need.

`trying.rs` runs them beside the files before the user sees any. This happens in a
trial, with the text that the editors have. A test or an import with a compiler's
error in its lines is left out, and the others run again.

## Tests of a line

`plugins/line-tests` tells which tests run the lines at the caret. A coverage report
adds all tests up, so each test has to run by itself for that. Three parts share the
work:

- **Cargo** (`plugins/cargo/src/covering.rs`) builds the tests as for a coverage
  report. Instead of the test programs, Cargo starts a line of shell that writes down
  their folder, arguments and environment, because only Cargo knows these. Then half
  of the cores run one test after the other, each with a profile of its own, and
  LLVM's tools read which lines it ran. Tests that share modules with the open file
  are first, so that the list has something to show soon. If a test starts a program
  of the project, the lines of that are among them. The tests are built again if a
  source changed during the build, so that the lines belong to a text that is known.
- **Projects** (`covering.rs`) saves the files as before every launch, chooses the
  packages, and gives the work (`FindCoveringTests`) to the module that asked. It is no
  task: it runs beside builds and other tests, and Build in Output does not show it.
- **The module** keeps for each test the lines that it ran, and the text that was
  built. `line_changes` leads from the text in the editor to that one. A line that was
  edited stands for the code that it replaced, and a new line for the lines around
  it if a test ran both. So the list stays useful while the user writes, and tells
  that it is about the former text.

Nothing runs before the user asks for it, and a new search ends the one before.

## Local history

`plugins/local-history` keeps the texts that files had. After each turn it looks at the
open source documents, and at those that the turn closed, because a file can be saved
to close its tab. `DocumentSession::baseline` counts how often the saved text was
replaced, by a save or by a change on disk. When that number grew, the text before and
the one after go to the work `KeepVersions`, which has the texts on the computer of the
user, also when the file is on another one. A closed file has no session, so whoever
changes one
reports the old text with `Shell::files_replaced`: a workspace edit and its undo, and
the discard of a change. `DocumentObserver::files_replaced` hears of it, and
`files_moved` takes the versions along with a file.

The store has a folder in the state directory, `history`, with one folder for each
file. That has the name of the file and a digest of its path, and holds the path and
one plain file for each text, named after its time. A text is written beside the others
and renamed, so a crash leaves only whole ones. They can be found and read without the
application, and only by the user, because a text may have secrets. The work deletes
what is too old or too much: for one file after each save, for all of them at its
start. A text that cannot be kept is told in Output.

The view is a review with a single file, whose bases are the versions. It holds the
file's ordinary document like the review of a project, so the comparison follows what
the user types. `ReviewModel::restore` names the command behind the Restore button,
which replaces the text of the session as one step for Undo.

## Trials

Tools can run as if some files had other contents. A `Trial` of the platform gives
a tool namespaces of its own. An overlay covers the folder of the project, so the
tool finds what was built there before, and what it writes goes to a folder that
is deleted afterwards. That lies in the `TrialSpace` that Projects shares, on a disk,
because the folder for temporary files is often in memory. All else that is mounted becomes read-only except for a
folder for temporary files, which also stands in for `/tmp`. The trial counts what
is still writable before the tool starts, because an older `mount` can ignore the
option without a word, and runs nothing if that is too much.

The tool cannot reach other programs either. The only network is the one inside,
and it sees no processes but its own. Sockets work on a read-only disk as well, so
the trial covers all that `/proc/net/unix` lists outside of the project. What the
tool leaves running ends with the first process of the trial.

A `TestPlan` of Projects runs tests in a trial, with the command and the build
configuration that the project has. The build and the tests have a limit each. The
time of the tests counts from the first one that the report names. Files that are
kept or set look new to a build tool, so it builds them in the trial and does not
take what the user has built meanwhile.

## Appearance

The workbench module registers `workbench.theme` and `workbench.scale`
(`crates/workbench/src/appearance.rs`). A `Look` is what both ask for now. The
workbench gives it to GPUI Kit's theme at start and after every change the
platform reports, and again when the window reports that the desktop
appearance changed. The library repaints every window. The workbench's own
colours (`crates/workbench/src/theme.rs`) are read from that theme once per
frame, so chrome, lists, text tones, the Settings layout, the editor and its
syntax highlighting all switch together. Decorations of an editor keep their
colours. Whoever makes some compares `theme_changes()` with the number of the
change after which they were made, and makes them again when it is another
one.

**Themes.** `"light"` and `"dark"` are the two themes of the library, and `"system"` is
the one of them that the desktop asks for. Named themes use the library's file format.
They come from `crates/workbench/themes/high-contrast.json`,
`crates/workbench/themes/desktops.json` and the folder `themes` beside the user's
settings file. User themes take precedence over the desktop palettes.
`Settings::watch_user_folder` follows that folder like the other [configuration
files](#settings), at most 64 files of it. A file that cannot be read, a theme without a
name and a name that is taken are told in Output, and so are those colours of the chosen
theme that the library would ignore without a word. While no theme has the chosen name,
the former one stays, so that a file can be replaced. The colours for the meaning of
names and for the changes in a review are chosen for the two themes of the library. With
a named theme they are its colours for the syntax and its hues.

**COSMIC Auto.** The window's appearance selects the bundled COSMIC Light or
Dark palette. On Linux a background task subscribes to the Settings portal's
accent changes and reads the initial accent. The workbench receives updates
through a bounded channel and applies them to a copy of the palette. Switching
away drops the subscription and the colour. Without a portal or a valid
accent the palette keeps its own colours. Changes to the desktop never write
to the settings file.

**Scale.** Sizes in the workbench and in the plugins that draw are written as
they are at 100%. `retrowork_workbench::px` turns them into pixels of the
window. The scale is the size of the library's text in proportion to its usual
one, because the library's own controls follow that size. GPUI's `px` is for
what was measured in the window, and for lines that are one pixel wide at
every scale. The saved sizes of docks are those at 100%. Switches, fold
arrows, scrollbars and the padding of fields in the library do not grow.

## Language servers

`plugins/language-server` (module `retrowork.language-server`) is the
language-independent client. Adapter modules depend on it and register a
`ServerSpec` with the `LanguageServers` service: name, the names of its languages,
the title of the language for status texts, program and arguments, initialization
options, `ServerRoots`, a start timeout and an install hint. What only one server does
is in the spec, too: the experimental capabilities it is told, the notification about
the state of its analysis, why it did not format, the command of its links to types,
and which item a web page in its documentation describes. The client itself treats
all servers alike. For rust-analyzer these are in
`plugins/rust/src/window/analyzer.rs`. The roots are two functions, which run beside
the files: one finds the candidate folder of a file, and an optional one finds the
workspace of a candidate. The crate of a module shares them with
`share_roots` in its function `works`.
`plugins/rust` supplies the nearest `Cargo.toml` as the candidate, and
Cargo's offline lookup finds its workspace (`ResolveWorkspace`), one candidate
at a time. The results are cached while their documents are open. A
lookup is cancelled when its last document closes. Failed lookups retain
the reason for Output and Project Health. The nearest open project owns
a failed candidate under its root. Retry Workspace Lookup drops that
candidate's cached error and looks it up again. Reopening a file
after closing the candidate's tabs also retries discovery. Workspace membership
is resolved on open and looked up again for affected documents after a
project refresh.

The client keys servers by adapter and canonical workspace folder. Each
workspace or standalone package has one server and one analysis
configuration. A Rust server gets the configuration of the project at
its exact root or Cargo defaults. Projects stores the Rust policy with the
machine-local configuration for that root. The dialog asks before granting
permission to run project code, and the local file is replaced before the
new policy takes effect. Build scripts and procedural macros start disabled.
Procedural macros require build scripts, and their initialization options
participate in the ordinary server reconfiguration. rust-analyzer's own check
on save stays disabled.
Save-mode changes restart the project's server through the same scoped
restart command used by the Language Servers view. RetroWork schedules the
selected Cargo check.
Closing a workspace project closes its documents and stops its server. A
library that stays open in a tab does not start the server again; analysis resumes
on reopening the project. Once the retained tabs have all closed, a fresh file open can start analysis
again, even if it arrived during shutdown. On restart or rapid reopening
the client waits for the old process to be reaped before starting another.

The Rust plugin sends `rust-analyzer/expandMacro` through Language Servers
using the negotiated caret position and synchronized source revision.
rust-analyzer performs recursive expansion with the existing project settings.
A newer invocation cancels the pending request. A reply for changed source
or policy is discarded, and switching tabs before delivery leaves focus where
the user put it. A successful reply opens an immutable source model with Rust
syntax highlighting, a title naming the macro and its call site, and no file
or editing session. File Finder indexes project files, so it does not offer
these snapshots. The platform excludes their tabs from session restore. A
snapshot becomes stale when the origin's revision or path changes or its tab
closes. Changes elsewhere in the project can affect future expansion without
changing that marker. The extension reports null results and errors, and the
Rust plugin presents an error reply intact in the same read-only document
view, labeled as a rust-analyzer report and shown as plain text. The server
sends diagnostics and any generated Rust as one string, and a diagnostic can
itself contain Rust examples.
The status message includes the effective procedural macro policy when
applicable.

Projects shows the modules of a target below its row when the Rust plugin has
registered a source-tree provider for Cargo. The work `ReadModules` reads them:
it parses the root file of the target, follows each declaration to its file by
the rules of the compiler, and goes on from there. It uses the unsaved text of open
editors in place of the saved files, which it gets once for each change, and keeps what
each file declares until the file changes. The same work tells which targets a file
belongs to, for the badges on their rows and to open the target of the active file.

A question names the targets on screen, the files whose targets are wanted, the
features of each target and the versions of all texts. The plugin asks again
when one of these differs from the last question: when a document changes or is read
again from the disk, when files are added or removed, when rust-analyzer notices that
another program changed a file, and when the build configuration changes. While only
the text changes, the plugin waits until it has stayed the same for 400 ms. An answer
replaces the rows of a target only if its modules differ, so that the tree keeps its
place. While an edit holds the file of a row, answers wait: when a module gets another
name, Projects finds its row by the file that it had. A crate is limited to 10,000
modules and a file to 8 MiB.

After the editor publishes a successful save and delivers its baseline, the
platform notifies document observers. The Rust plugin matches Rust sources
and manifests to open Cargo workspaces and runs the selected Cargo check
in the work `CheckProject`, one for each check. Its active task and single pending
request are independent of explicit project actions. A newer eligible save
supersedes the running task and replaces the pending request. Only an
unsuperseded result is published, and the pending check starts after process
cleanup. Closing the project or changing the check mode or build
configuration invalidates its previous request and result.

Save checks use the active profile, features, target and environment, and
cover the workspace's targets, including members outside its root. They omit additional
build-command arguments. Cargo's build and target artifacts go to the folder
`retrowork-check` in the target directory that the metadata of the workspace names
(`WorkspaceDetails::build_folder`). It stays there, so a check after a restart compiles only
what has changed.
Cargo invocations still share their package cache. The task runner limits the
size of Cargo records. Problems reports an incomplete result when a record
is too large or Cargo reports more than 1,000 diagnostics.
Projects lists save-check diagnostics separately from explicit action and
language-server results. An already open editor gets save-check marks only if its saved
revision still matches the one at check start. A change to the revision or
baseline hides those marks.

The client advertises work-done progress support, accepts progress
creation requests and tracks begin, report and end notifications per process.
The status contribution prefers work from the active project and shows other
active work when the selected project has no work to show. It also includes
the selected project's workspace lookup failure when another project is
working, and shows the failure alone after the work ends. The Rust adapter
supplies project names and exposes server failures to Project Health through
the Projects service. Progress ends on the matching token's end notification
or when the process stops. The newest active operation is shown when progress
overlaps. Clients can keep up to 64 active tokens per server. An empty answer
sent for an action requested during loading is treated as incomplete.

Each server connection has one timer for initialization and the earliest
queued request deadline. Interactive requests expire after eight seconds, or
after thirty seconds from queuing if they overlap server-reported work.
A search through the whole project, such as one for references, has a minute:
the first one for a name that is used everywhere makes the server analyze most
of the code. The first request of each kind may take as long as the adapter
allows, also a minute for rust-analyzer, which builds there what later answers
reuse.
Repeated progress reports cannot extend that deadline.
Expiry removes only the expired requests and queues best-effort cancellation.
An interactive timeout marks the server unhealthy and lets the user retry on
the running connection or restart it. A successful reply to an interactive
request queued after the timeout clears the mark. Diagnostic requests release
their slots silently. A late reply cannot clear the mark or change a document.
A new process gets a new generation and receives the current open text after
initialization.

Project Health keeps discovery failures separately from open sessions.
The failed lookup uses the same canonical directory as a successful open
when available, with an absolute retry path for missing folders. Retry repeats
the original operation under the same rule for creating configuration, and uses
a configuration that has appeared since. A retry replaces its
original failure on another error and clears it on success, even when a
restored symlink resolves to a different path. Build failures belong to the
session that started the build. Run, Test and cancelled builds leave the
previous finished build's health in place. The health entries are in memory.

The Cargo provider asks rustup for the active toolchain at the workspace root
and its reason, then queries that compiler for its version, host and targets.
Discovery and workspace lookup use bounded subprocess captures. Configuration
facts carry the selected toolchain and availability into project health,
explicit actions, automatic checks and the Rust server adapter. The lookup of a
server's workspace uses the open workspace's selected Cargo for known members and
resolves standalone launches itself. An explicit restart repeats the standalone lookup
before launching a replacement. Rustup launches use an explicit toolchain and
executable. Managed and system toolchains put only the selected Rust
executable names on a private PATH prefix. Each launcher execs the original
path so wrappers can find sibling tools. SDK tools keep their configured
lookup order. The task runner keeps the launchers until the process group is
reaped. It checks their execute permissions before starting a tool and reports
how to set `TMPDIR` if execution is denied. Checks on save invoke the resolved
Clippy executable, whose driver must be alongside the actual binary. The
analyzer uses a private Cargo home for tool lookup and passes the configured
or inherited Cargo home to workspace commands for configuration and caches.
Rustup invocations disable automatic installation. The analyzer receives an
explicit source path when available and skips sysroot discovery when sources
are missing. Neither case invokes its installer.

Projects watches ancestor toolchain files, rustup settings and paths for
the selected compiler and checked components. The existing project refresh
publishes new facts and reloads the affected Rust server with current
documents. A read after initial watch registration catches tool changes before
the first watch was attached. Initial discovery failures include available
toolchain diagnostics alongside the manifest error. On reload, toolchain
facts can still update while the last valid target tree and profiles stay
in use. A running action keeps its original process specification. Build in Output keeps the latest background tool
invocation when it starts a new foreground action. Component recovery
commands apply to rustup-managed toolchains. PATH and custom installations
use their own package or distribution instructions.

Open project sessions merge filesystem events into one batch at a time.
A 250 ms window coalesces changes, and a pending batch survives when the
session already has discovery or launch preparation in flight. The worker
reads Cargo metadata and settings facts using the same limits as project
open. It also rereads the directories the user has expanded, within the
existing navigation bounds. If the RetroWork configuration cannot be read or
validated, the tree uses its last valid logical mappings and reports the
configuration error in Output. An overflow or watcher error requests full
reconciliation and checks the current watch set. Projects watches directories
nonrecursively, up to 1,024 per project, and inspects at most 32,768 entries
when updating that set. The walk prunes build output, Git and RetroWork state,
skips directory symlinks and starts explicitly at known external member roots.
Each parent watch is installed before its children are listed. Moves and
removals invalidate watches for the affected directories and their descendants,
even when a directory returns to the same path. The discovery worker snapshots
input stamps before publishing the project. Installing or restoring watches
queues a tree and discovery read and compares current stamps with the last
ones. A changed input refreshes analysis even when Cargo reports the same
packages and targets. An unchanged project keeps its running analyzer.
Lost events invalidate the bounded watch set. Explicit discovery inputs watch
their resolved backing parents. The worker checks linked inputs every five
seconds for changes in the resolved path, file identity, size or modification
time. This detects intermediate link changes outside the watched directories.
An incomplete watch set also triggers periodic reconciliation. Unchanged
linked inputs need no discovery or analyzer restart.

Publication updates only the originating session. Package names and target
kind/name identities survive metadata changes. Open documents and running
tasks keep their existing handles. Removed selections fall back to the
project root, and removed launch choices are reported in Output. Reopening
also omits choices whose target is missing and keeps the remaining choices.
Only configuration editing writes the stored launch settings. On a
provider error, the old metadata remains in place with the error in Project
Health. The tree can still follow source changes using the last good
metadata. The Rust adapter restarts the affected workspace server after
successful changes to discovery inputs, and the new process receives the
current open editor revisions. Open documents whose membership may have changed
have their root looked up again. A document that changes
roots closes on the old server and opens on its new server with its current text.
The previous server stops once it has neither a routed document nor an open
project. Ordinary source edits use existing editor
synchronization and rust-analyzer's own filesystem observation. The project
watch tracks local workspace inputs and known member manifests. It filters
build and version-control output and leaves machine-wide configuration
outside its scope.

The language-server log view uses the active project and falls back to a
standalone document's server when no project is selected. For each server it
keeps the last 128 trace entries, each up to 512 characters, plus the existing
20-line stderr tail. The trace contains lifecycle events, request methods and
response IDs, work-done updates and server log messages. It stores no
protocol payloads. A replacement process starts a fresh log.

The protocol is not implemented here: `lsp-server` frames and serializes
messages and `lsp-types` supplies their types. The client reads frames itself
only to enforce a 64 MiB message limit before allocating, because
`lsp-server` sizes its buffer from the untrusted `Content-Length`. A server runs in the
work `RunServer`, beside the files, as a `task::Process` of `retrowork-host`: its own
process group, piped standard streams, the last 20 lines of error output kept for
messages, and the group killed before the leader is reaped. The work puts the id of its
own process into `initialize`, with which the server ends if nobody is left to stop it.
The error output is read on its own thread, so
the report of a server's end first waits, up to the stop grace period, for
that output to end; a process that left the group and still holds it can
therefore delay the report and its last lines are then not waited for.

The platform calls `DocumentObserver::documents_changed` after every turn. The
service compares each open document's editing-session revision with what it
sent and queues `didOpen`, `didChange` (full text) or `didClose`; Save As is a
close and an open under the new URI. Each notification is sent only if the
server asked for it in `initialize`: open and close support and change
support are tracked separately. Versions grow by one for every message
that was queued, also across restarts and renames. Text goes to the work as a rope
snapshot, which it makes a message of the protocol. The Editor installs a
loaded file's session when the read completes, so documents are sent before
they are first drawn. Documents without a session (read-only files) are not
sent.

The window counts the messages that a server has not read yet, and the work tells it
each time 16 more are written. With 64 of them the window sends no more; the document is
sent again with its latest text in a later turn, once the server has caught
up, so stuck servers delay synchronization but never block input and changes
coalesce instead of piling up. Requests to the client are answered beside the server with
`MethodNotFound`. The server waits for that answer, so if 64 of them wait to be
written, the connection ends and the server is marked Failed with the
request's method. If writing fails, a server that is crashing is described
by its exit; one that only closed its input is stopped and described by the
write error. Either way its process group is killed, which also ends output a
descendant may hold open, so the reader reports the end exactly once.
`window/showMessage` errors and warnings go to the Output.

Lifecycle is driven from the UI thread. The question `FindFolders` finds the root of
each file that was opened, and the first document for a root starts its server;
files with the same root share it, so nested projects get their own server
whatever order they open in. `initialize` is the first queued message and nothing else is sent
until it is answered; `initialized` follows. A missing program, an `initialize`
error, the start timeout, a malformed message or an unexpected exit marks the
server Failed with a reason that includes the exit status and last error line,
writes it to the Output with the way to recover, and ends its waiting
requests. These background events never replace the status bar, which reports
the user's own actions. A server that was ready and then stops by itself starts
again at once, up to three times within three minutes; the last diagnostics stay
until it has read the documents. One that never got ready, or that stops more
often, waits for the user, so nothing loops. **Tools > Restart Language Servers** stops
every server and starts a new process, which receives the open documents
again. Stopping sends `shutdown`; the reader sends `exit` only after the
server has answered it. The process group is killed after two seconds at the
latest, also when the server never answers. The same happens to all servers when the
window closes.

`LanguageServers::request` first sends pending text, then a request for one
document; at most 64 requests per server wait. Each process has a generation.
An answer is applied only if its request is still pending in the current
generation and the document still has the same session revision and path;
otherwise it is dropped (cancelled, restarted) or reported as `Outdated`.
Save As keeps the revision, so the path tells a moved document apart. A
request for a document with edits its server does not accept is `Outdated`
at once. `cancel` removes the
request and sends `$/cancelRequest`; its reply never runs. The Language
Servers view lists each server's folder, state, open documents and restarts.

### Positions

The client offers servers UTF-32 columns, counted in characters like the
editor, and falls back to the protocol's UTF-16 columns. Positions are
converted against the document's text (`text.rs`), clamped to the text, and
become one-based `TextPoint`s.

### Diagnostics

`textDocument/publishDiagnostics` reaches the UI thread as a connection event.
The client asks servers for versioned diagnostics. Diagnostics are applied
only for a document of the current process, under its current path, whose
text has not changed since it was last sent, and with the version of that
text, if they carry one. Others are stale and dropped: a delayed publication
for version 1 never reaches a document that was sent version 2. At most 1000
per document are kept, sorted by place, on the document's `DocumentSession`.
That session is the one shared object both sides already hold: the workbench
editor underlines the diagnostics with GPUI Kit's text decorations, again after
every edit so their offsets fall inside the text; Projects' Problems view lists
them after the task problems of the same severity. The toolkit's own diagnostics
are not used because they open a popover under the pointer. No module depends on
another for this. A restarted or failed server's diagnostics are cleared; so are
those of a document saved under a new name.

rust-analyzer publishes diagnostics only when they change, so after a dropped
publication it may publish nothing for the current text. A server that offers
`textDocument/diagnostic`, as rust-analyzer does, is therefore asked for the
diagnostics of the current text whenever a publication is dropped as older;
the answer goes through `request`, so it too is dropped if the text changed
meanwhile. Shown diagnostics are kept across edits until newer ones arrive
rather than cleared at every edit, which would leave a document without the
errors it still has.

At the end of its indexing, rust-analyzer also drops the search for
diagnostics that is under way and publishes an empty list. Only an edit, or
opening the document, makes it search again. When a server says that it is at
rest again, its documents are therefore closed for it and opened again, unless
its workspace has to be read again first.

### Semantic highlighting

The Language Servers module observes the active document after
synchronization. When the server offers full semantic tokens, it asks for them
after 180 ms of quiet, using the server's negotiated legend and column encoding.
The observer
keeps one request or result and withdraws it when the active tab, path,
revision or analysis epoch changes. Semantic refresh requests invalidate
only semantic colors. A reply must match the synchronized document and
process before it can publish ranges. The session exposes those ranges only
for its current revision. Until newer ones come, the editor keeps the colors it
shows and moves them with the text, so that they do not flicker while the user
types. Text that takes the place of other text has only the syntax colors until
then; when a tool changes the text, the lines it leaves alone keep theirs. All of
them go when the session drops them, which it does when highlighting is switched
off or the document shows another file. Undo and redo need fresh tokens like any
other edit.

The workbench uses GPUI's text decoration collection to add foreground
colors to the existing Tree-sitter styles. The live
`editor.semantic-highlighting` setting disables the request and the layer.
Sources over 256 KiB skip the request. Replies with more than 16,384 tokens
are discarded before decoding and the editor shows the same limit message
as for oversized sources. Full responses share the language client's
existing message size limit, bounded queues and cancellation. The editor
uses syntax colors while waiting and whenever semantic analysis is unavailable.

### Occurrences of the name at the caret

Once the caret of the active source has rested for 150 ms, the Language Servers
module asks for the places that mention the same name, with
`textDocument/documentHighlight`. `DocumentSession::set_occurrences` keeps at most
1,000 of them with the revision that they were found in, and `occurrences` returns
them only for that revision. While the caret goes from one of them to another,
nothing is asked again. A failed request leaves the text without marks and says
nothing. Every view of the document draws them behind the text and in the middle
lane of the scroll bar, also in a review.

### Formatting

The Language Servers module sends `textDocument/formatting` or
`textDocument/rangeFormatting` for the synchronized buffer. It converts the
selection and received edits with the server's position encoding and reuses
the language edit range checks. A reply must still match the document's path
and revision. The editor installs the result as one undoable edit of the lines
that differ and maps the caret through the edits. rust-analyzer picks
the Cargo crate edition and runs rustfmt from the source directory, so the
project rustfmt configuration applies. Its range formatter requires nightly.
An explicit organize-imports action kind adds the Code menu item. For a
generic code-action provider, the document observer probes only that source
action after synchronizing the active buffer. It keeps at most one pending
probe and scopes its result to the document path, text revision, server
process and analysis cycle. The server records each transition from idle
to active analysis as it handles progress. This expires previous results
even when progress begins and ends in one inbox batch. Discovery resumes
when analysis is idle. A later turn can retry a transient failure. An
applicable edit adds the menu item. Invoking it requests the action anew
and uses the checked language edit flow.

The Editor owns the pre-save formatter registry. Its language-server entry
checks `editor.format-on-save`, off by default. Save and Save All reserve a
single write and keep the original snapshot until formatting succeeds for the
same revision. The save worker receives the formatted snapshot on success or
the original on failure, timeout or stale reply. A newer editor revision
remains dirty. Save As uses its destination transaction, and project launches
save their approved revisions directly. Explicit request errors retain their
diagnostic. A null rust-analyzer result leaves formatting unconfirmed and
uses the original snapshot. Separate process diagnostics remain in the
bounded log of the server, a source of the Output pane. An explicit empty edit list completes
formatting without a replacement.

### Explicit assistance

`documentation.rs` fills the Documentation pane. While the pane is on screen and
not pinned, it asks for the hover text and the signature at the caret once the
caret rests, as background requests that never delay a command. A question
belongs to a document, a path, a text revision, an analysis epoch and a place.
Any other place withdraws it, except within the word that the last answer is
about. The last answer stays for a moment while the next one is under way, so
that the pane does not flicker. `documentation/page.rs` turns the answers into
Markdown, which the workbench draws with the text view of the component library.

`types.rs` fills the Types pane in the same way. It asks for the symbols of the
document, and then for the inlay hints in the innermost function around the caret.
It asks again when the text changes and when the caret comes to another function.
The hints are put into copies of their lines, which the pane shows as lines of code
whose marks are annotations. The editor never gets them.

`assist.rs` runs Complete, Rename Symbol
and Code Actions for the active document's cursor, one request at a time; a
new request withdraws the one waiting. Answers are read in `answers.rs` with
`lsp-types` into choices, capped at 1000 items. Actions that the server does not allow
stand last, with its reason.
`assist/replace.rs` sends a rule of rust-analyzer's structural replace the same
way. It first asks which code has the new form already and leaves that alone,
since `load($x)?` still has `load($x)` in it. The edit is always shown before it
is made. `git/workbench/repeat.rs` of the Projects module makes such a rule from
the change at the caret: it takes only this change back, and the module that
registered the language compares the two texts. For Rust, `rule.rs` finds the
smallest expression, type or pattern that is different, and leaves open what both
sides have in common.
Rename Symbol and each extraction ask for the name in a dialog (`Shell::ask_name`),
which runs Rename Symbol with the answer. The dialog opens at once, so that nothing
typed gets into the text. Meanwhile `assist/rename.rs` asks with
`textDocument/prepareRename`, and `Shell::change_name_request` puts the server's name
for the symbol, or why it has none, into the open dialog. A refused name is asked for
again with the reason, unless the user went on elsewhere. `assist/moved.rs` renames files together with the code that refers
to them. It asks with `workspace/willRenameFiles` through an open document of the
server, and adds the renames of the files to the edit that comes back, so that both
are shown, applied and undone as one. The same follows when a new name for a symbol
gives other names to files, because rust-analyzer then leaves the code out of its
answer and expects this question. If the server fails, the user decides whether
the files get their new names without the code. Projects does not know about
servers: it asks the `References` that a module has registered with
`ProjectWorkspace::register_references`. `module_files.rs` of the Rust plugin says
which files and folders belong to a module.

The Refactoring view is a tree with the heading, then its choices; its
input field holds the rule of Replace Structurally. Activating a choice or
submitting the field prepares the edit. The adapter reads text edits and ordered
create, rename and delete operations with `lsp-types`. A folder that is renamed
becomes one operation for each file in it. It checks the
open-document revisions recorded when the request was sent and the optional
versions returned by the server. Before sending rename or code-action
requests, the work `KeepBaseline` fingerprints bounded, non-ignored files
within the server's root, and keeps that until the edit is carried out or given up. The
budget is charged for every byte consumed, including invalid text and growth probes.
The initial response discovers the closed targets. If their contents and
identities match the snapshot, the adapter queues temporary document opens
and the retry in order on the same server generation. The adapter closes
the temporary documents after the result, cancellation, or timeout. A
retry that introduces an unsynchronized existing closed file is refused.
To retry a code action that came with its edit, the adapter requires a unique title and
kind in both complete server responses, including actions beyond the display limit.

The client declares `codeAction/resolve` for `edit`, so a server lists its actions
without computing what they change. `Assist::resolve` asks for the edit of the chosen one.
If that edit names closed files, only this request is repeated with their texts.

The command of an action runs with `workspace/executeCommand` (`assist/command.rs`),
after the edit that the action itself may have. While it runs, the server asks for its
changes with `workspace/applyEdit`. These go through the same checks, preview and undo.
The server hears whether a change was made once the user has decided, so a command has no
time limit. Closed files are compared with how they were before the command. They cannot
be opened for the server first, because a command cannot be repeated. An edit that no
command of the user asked for is refused. A command that the server does not advertise is
one for the editor, and its action is not listed.

The edit that comes out of this is a [`WorkspaceEdit`](#edits-across-files). Files can
only change in the server's root and must be regular and UTF-8. The adapter carries the
original file through ordered moves. The preview shows the original and final paths, or
a deletion if the file is removed during the sequence. A path that Create uses in
between belongs to the new file. The workbench draws the preview with `similar` and the
diff view of GPUI Kit. Several paths or any closed one need the user's yes. If the
change leaves blanks to fill in (`DocumentSession::replace_with_blanks`), the editor
selects the first one, and `sources/blanks.rs` in the workbench takes Tab, Shift+Tab and
Escape until the last one is reached. Undo Language Edit checks the entire transaction
again before changing any file. A code action whose only new file is a source opens it
after the write. Undoing a creation closes the file's tab in the UI turn that commits
the edit, and only if the tab still holds what the edit wrote. An undo refused earlier
or later leaves every tab open. If the closed tab was current, the document where the
action was asked for comes to the front.

### Navigation

The editor reports its cursor to the session (`DocumentSession::cursor`).
The Go commands (`navigation.rs`) ask the active document's server for
definitions, declarations, type definitions, implementations, references,
document symbols or call hierarchy. Language Servers uses the providers
advertised in the server's initialization response to determine the
availability of each Go and Code command. Menus and the command palette use
the same disabled reason. Capability registration is static.

Outline is a tree contributed by Language Servers in the lower pane of the left
dock. While visible, it requests `textDocument/documentSymbol` after a short debounce and shares
the document-symbol decoder with Document Symbols. The plugin keeps one question,
keyed by document, path, text revision and server analysis epoch. Changing that key
or hiding the view withdraws it, and a reply is checked against the current key.
The symbols of the last answer are kept apart from the question. They stay on screen
while the text is newer or the server is at work, until the next answer for the same
document comes. The document session moves their places along with each edit
(`DocumentSession::follow_places`), so a row leads to where the server's selection range
is now, and the highlight is the deepest symbol range around the caret. The names of
both answers are compared, and a symbol that is in both, or that took the place of
another, keeps the id of its row. The tree therefore keeps its position. It scrolls to
the highlight when the user moves the caret, but not when typing does
(`Followed::MovedCaret`). The workbench sees the input, so it tells the two apart and
counts the moves by the user in the session (`DocumentSession::cursor_moves`). A move
counts when the text is the same as before and the last input was not a key that writes:
typing a closing bracket that is there already moves only the caret. Refresh requests never move focus. The tree shows up to 1,000
symbols and keeps all branches expanded. Legacy flat replies stay flat.
A document without known symbols, an unserved one or a server without document symbol
support shows an empty state with the reason.

Go to Symbol is a `Chooser` over the window (`navigation/symbol_search.rs`).
Each nonblank text uses `workspace/symbol` on the server of the source in front, or
else of the active project, or else of another open source. A `ServerKey` names the
server without any document, and the list starts the one of an open project if it
does not run. After every turn the list compares what the server knows (`Serving`)
with what it knew when it was asked. So the server is asked as soon as it is ready,
and once more when it has read the project. Typing cancels the outstanding
request or file work; the previous rows stay until the new ones come. The server
returns matches in no useful order, so the plugin ranks them by how well their
name matches and lists a place once. At most 1000 symbols with file locations
are used. The client does not advertise lazy location resolution.

Call hierarchy uses `textDocument/prepareCallHierarchy` and requests both
incoming and outgoing calls for up to eight prepared items, one request at
a time. It publishes both directions together, up to 500 peers each, and
opens the peer's selection range. An empty reply during indexing stops the
search and asks the user to retry after analysis is ready. A new search
withdraws the active stage.

Every request uses the document revision and server connection. A numbered search
accepts only its own reply. An answer for a source that was edited, saved under
another name or closed meanwhile is refused with a message, because it may be
about another name.

One worker thread (`files.rs`) looks at every distinct file that an answer names:
it resolves the path to its document identity with `document_file::identity`, as
the Editor does, and reads the text within the Editor's size limit. An open
document is taken from the text that the server had when it was asked. The UI
thread therefore never touches the file system for an answer. The positions are
converted there from the negotiated column encoding, and each line is listed once
with all its marks. At most one job runs and one waits. Starting a new search
cancels both; the running job stops before its next file and delivers nothing.

The results are a [list of found lines](#lists-of-found-lines) in the References
view, which gets the keyboard with the line of the search selected. The file of the
search comes first, then the others by path. Paths are relative to the project, or
to the folder above it when one of the files is beside the project. Calls are in
two groups, one with the lines that call and one with the functions that are
called. A single definition, declaration, type or implementation opens at once.

## Running tools

`retrowork_host::task` runs a tool of a place in its own process group and streams
its stdout and stderr as lines. `retrowork_host::run` does that for a work, which tells
the lines on as it likes and stops the tool when it is asked to. The escape codes of a terminal are taken out
of the text, and a line keeps which of its parts got a colour or another look.
Lines are cut at 8 KiB; at most four batches
of up to 512 lines wait to be consumed, and a batch is held until the UI has
applied it, so a tool that floods its output is slowed by its own pipe
instead of growing memory. Partial batches are delivered after 30 ms.
Cargo can read larger structured stdout records to identify test executables.
It keeps rendered lines within the 8 KiB limit before Build in Output or Test
Results stores them.
The task owns its process group: when it ends, by itself or by
cancellation, every process still in the group is killed before `Finished`
is reported. Cancelling sends `SIGTERM` to the group and `SIGKILL` two
seconds later if the task has not finished, also when the leader has already
exited and only descendants remain; a dropped handle of an unfinished task
kills the group at once. If the leader exits while a descendant keeps the
pipes open, the descendant is killed two seconds after the exit, so a task
always ends with exactly one `Finished` event. Only the time in which the
runner waits for output counts: when the UI or the connection to another
computer is held up for longer, all that the tool wrote before its exit still
arrives. The leader is reaped only
after its group has been killed, so the group id cannot be reused by an
unrelated process while signals may still be sent. If starting fails part
way, for example when a thread cannot be created, the group is killed and
reaped before the error is returned.

`task::capture` has one deadline for the whole run, covering the leader's
exit and reading both pipes; it applies the same leftover rule and kills the
group on every error. Processes that leave the group (`setsid`, `setpgid`)
are not stopped or waited for; if one keeps a pipe open, the thread reading
that pipe stays alive until it exits, but the task or capture still ends on
time. Build in Output keeps the newest 10,000 lines and says how many were
dropped. A `TextLog` holds them. The workbench reads from it what was added
since the last frame, so a new line does not copy the ones before it.

Cargo discovery reads manifests with `cargo metadata --no-deps`. If the
workspace already has a lockfile, a second `cargo metadata --offline --locked`
query reads the dependency graph. Both queries use the selected Cargo toolchain
and the existing process bounds and cancellation. Failed resolution keeps the
workspace model and requested dependency requirements and adds a Project Health
entry linked to Reload Project. Discovery executes no project code. Build, Run
and Test can execute build scripts and procedural macros.

Projects renders transitive rows only where their parents are expanded.
Cycles end at the repeated package. When a list, depth or total-row limit
leaves more edges, **More dependencies** opens that part of the graph on a
separate page. **Back to Workspace Packages** returns to the project tree.
A selected dependency restores to its owning package because the graph can
change between sessions. The graph supplies canonical source directories,
Git checkout roots and linked library targets. A Git dependency can share
modules across package directories within its checkout. File Finder excludes
registered Cargo caches even when the graph is unavailable. Discovery resolves
relative Cargo homes against the Cargo invocation's working directory and
registers those cache roots with the workspace-only model. Finder adds discovered
sources to its bounded index only when the user chooses Include Dependency
Sources. Language Server takes dependency ownership from the current graph,
preferring the originating
workspace when it also owns the source. That choice expires when the owning
project closes or drops the dependency. The Editor exposes read-only text and
cursor to Language Server. If discovery protects an already-edited source, its
unsaved text stays in crash recovery and can be exported to another file.
Clean dependency tabs follow changes on disk while staying read-only.
When reload makes a local dependency a workspace member, the same tab becomes
editable again if filesystem permissions allow it.
The platform checks protected paths while planning and applying workspace edits.

## Settings

`retrowork_platform::settings` holds typed settings. A module registers each
one with `ActivationContext::setting`: a `section.name` key, a typed default
that `serde` writes to TOML, a description and optional checks. Registration
is staged and committed with the module, and removed when it stops. The
`Settings` service is core-owned, so every module can read it.

The value in effect comes from the default, then the user file given to
`PlatformBuilder::user_settings` (the demo's `--settings`, by default
`$XDG_CONFIG_HOME/retrowork-demo/settings.toml`), then the project file
`.retrowork/settings.toml` of the active project. Projects sets the project
folder with `Settings::set_project` when a project opens, closes or becomes
active through its tree; with several open projects only the active one's file
applies. `Settings::entries` reports every setting's value in effect, source,
default and documentation.

The user file is read once every module is active, so values are defaults during
activation. The project file is read when its project becomes the active one. Its values
count as soon as they are there, and those of the former project no more at once. Each
file has a limit of 1 MiB, is parsed with `toml` and checked as a whole: every key must
be registered, every value must deserialize to the setting's type with `serde` and pass
its check, and a `user_only` setting may not appear in a project file. A setting that
needs a restart is always `user_only`, because its value is fixed at start-up, before
any project opens. Only a regular file is read, so a FIFO or a folder at that path is a
problem, not a hang. Any problem rejects the file; its values from the last valid read
stay in effect and each problem is reported with file, key and reason in the Output,
once per distinct set of problems, and in `Settings::problems`. A missing file is valid
and empty. Start-up never fails because of a settings file. An invalid file of a newly
active project applies nothing. Settings that need a restart keep the value they had at
the start; a later value is reported as pending.

`ConfigFiles` has the texts of configuration files for the window, so a module can read
them at any time. The work `KeepTexts` runs beside the files: it tells each text that is
another than before, and writes what the window changes. The settings, the shortcuts and
the themes of the user are one such set, at the user's computer; the settings of the
project are another one, at the computer of the project. A module adds files beside the
user's settings with `Settings::watch_user_file` and `Settings::watch_user_folder` while
it is activated, and reads them with `Settings::user_files`, whose `revision` is another
one after each change.

A change of the window counts at once and is written after that. Several changes of a
file are written in their order, the later ones together. If another program has changed
the file meanwhile, the change is made once more in its new text. If the file cannot be
written, the user is told and the change is taken back. A window that closes waits until
all is written.

The work watches the folder that holds each file, or its nearest existing ancestor while
that folder is missing. It reacts to what can change a file or one of its folders:
creation, modification, removal, a closed write and lost events, but not to opening and
reading. For files that are reached through links it watches the real folders, and also
those that hold the links, so replacing a link is noticed. Each time it first moves its
watches to the folders that exist now and then reads. So a change made around a read is
not missed. A folder that vanished or refuses a watch passes to its parent; after each
watch the path is checked again, and a folder that appeared meanwhile below the watched
one is watched instead. New watches are placed before unneeded ones are removed. Any
number of events between two reads count as one. While the system has no watch for one of
the files, all of them are read again each second.

The Settings document (`workbench.settings`, File > Settings…, Ctrl+,) belongs to the
workbench module. It is a provider like any other: a `ViewContent::TreeForm` whose list
has the sections of the settings files, with a field above it that finds settings.
`Settings::entries` tells it the type, the options and the state of each setting, and
from these it chooses the control. The options of a setting that `offers` some, such as
the names of the themes, are asked for each time. A changed value goes to
`Settings::set_user`, Reset to `Settings::reset_user`. Both change only the place of
that value in the user's file, by the spans that `toml_edit` reports, and check the new
text like a file that is read. Commands such as View > Theme use the same way. The
buttons of the page have `EnsureFile` make a missing file with every applicable setting
described in comments, and open it as an Editor `projects.source` document.

## Command keymap

Plugins contribute commands and default chords through the platform. The
workbench builds one effective map for its two supported GPUI scopes.
`Input && mode == editor` matches source editor focus. The Workbench root
predicate excludes that editor scope so removing a binding in the editor
cannot fall through to its Workbench default. The same resolved table feeds
GPUI dispatch, menus, shortcut tracing and the Keyboard Shortcuts document.
The palette also lists argument sets supplied by effective shortcuts in its
opening context.

The optional user file `keymap.toml` lies beside `settings.toml` and is one of the
[configuration files](#settings) that the window follows. Each non-comment line is
parsed as a TOML assignment with a context and quoted command ID. A valid assignment
replaces that command's bindings for the context and the same arguments and takes its
chord from default bindings of other commands, or removes the command's bindings if its
value is `false`. Invalid assignments report path and line and leave other assignments
in effect. A file that cannot be read keeps the previous map, and a missing one restores
the defaults.

The workbench builds the replacement map before swapping its command bindings
on the UI thread. GPUI's whole-map reset preserves other actions by carrying
their bindings forward. Chords in the same scope shared by distinct commands
are listed in the shortcuts view, and conflicts involving a user binding also
appear in Output. User bindings take precedence over defaults, and the last
one in the file takes precedence when user bindings conflict. An unavailable
command yields to another available command that shares its chord.

The shortcut dialog (`workbench/shortcut_dialog.rs`) opens for
`FocusTarget::ShortcutOf`, from the palette and from the Keyboard Shortcuts
document. While it has the keyboard, the workbench's keystroke interceptor
hands it every key before GPUI dispatches it, so a chord in use can be pressed
without running. `Keymap::change` rewrites the lines about the command in the
file and keeps the others.

The map covers registered platform commands. GPUI widget actions and the
context-menu opener actions keep their library and workbench bindings.
There are two fixed scopes, one keystroke per binding and one user file.

## Command line and later starts

The names on the command line become absolute paths before the window opens; a
name without a file or folder ends the start with an error. A module of the
application opens them after the session is restored: files at once, folders
one after the other, because only one project is discovered at a time.

The process that shows the window holds a lock on `window.lock` in the state
directory and listens on `window.sock` beside it. A start that does not get the
lock sends its paths there as one line of JSON and waits until the window has
taken them. When the other process ends in the meantime, it gets the lock and
opens a window itself. Whoever has the lock replaces the socket, so one that a
killed process left behind is harmless. `--no-state` uses neither.

## Persistence

State (open documents with the state each keeps, such as a filter or a
cursor, active document, editor groups, active views, dock layout and module
sessions) is
one JSON file in the state directory, local to the machine. Saves write a uniquely named temporary file, fsync it and
rename it over the target, then fsync the directory on Unix. A file that
cannot be read is moved aside, never deleted; a file from a newer schema is
left untouched and the session does not save over it.

Saves run on one background writer. It keeps the active snapshot and the
newest pending snapshot, never overlapping writes. Failed snapshots remain
dirty and retry with capped exponential backoff; repeated error messages
are suppressed separately from save progress. An explicit flush waits for
the requested revision, a new failure, or its deadline.

Normal File > Exit, the quit shortcut, and window close stop input and close
the completion inbox. The platform asks modules to stop and takes ownership
of their cleanup workers without waiting. The exit thread gives session
persistence up to ten minutes and then waits for those workers and for the works of
all places. This also works
when the session has no persistence writer. A second quit request kills the
programs of this computer and skips the wait, so the latest session may be
incomplete. Only a program that is just being started holds it up,
as it can only be killed after that.
The status bar shows that shutdown is in progress, and `workbench.quit`
records how the wait ended.
The final GPUI quit hook has a shorter fallback wait within GPUI's
200 ms shutdown allowance. Shutdown rejects new snapshots and prevents
further writes after the active filesystem call returns. OS filesystem calls
cannot be forcibly cancelled, so a timed-out write may finish afterward.
Startup state loading remains synchronous. One live application owns a state
directory; cross-process locking is not implemented.

### Session restore

The platform reopens the saved documents in their order and activates the saved one
before the first frame. Their tabs are there at once, and each asks for its file like
any other. The platform follows each reopened document through `ViewProvider::loaded`
until that says how it went. One that failed, such as a file that is gone or has grown
past the size limit, is closed at the end of that turn, named in Output and taken off
the restored count, so it is not saved again. A document the user opens keeps its tab
and shows the reason instead. A source document saves its cursor; until its file has
loaded it keeps the restored one, and the editor moves there once the text is shown.

Modules keep their own part of the session through `SessionState`, registered
with `ActivationContext::session_state`. `save` runs after every turn and once
more when shutdown begins, before modules stop, so a cursor moved without a
platform turn is saved too. `restore` receives the saved value once after
every module is active. A value of a module that is not loaded stays in the
file for a later start. `PlatformBuilder::start_empty` (the demo's
`--no-restore`) opens no documents and tells modules not to reopen anything;
they keep only what outlasts a session, and the empty session is saved as
usual.

Projects saves the open project directories in opening order, the item
selected in each tree, the active project and up to ten recent projects. It
reopens them one at a time through the ordinary discovery worker, so the
first frame never waits for a build tool. Reopening never creates
configuration: a folder that needs one and lost it is skipped and nothing is written into a
project. While projects reopen, Open Folder reports that discovery is
running and File > Recent Projects is disabled; Stop ends the restore and the
remaining projects stay closed. File > Recent Projects is a choosing command;
an entry whose folder or configuration is gone is removed when chosen.

Session restore and crash recovery stay separate. The state file says which
tabs were open; the recovery file holds unsaved text. Restoring a draft opens
its document by its key, so a tab that the session already reopened receives
the text and no second tab appears. A draft whose file is gone stays offered
even though the session skipped the file.

### The tabs of a project

A document belongs to the innermost open project around its
`Document::subject`: its file, or what `ViewProvider::subject` names, such as
the folder of a review or the file of a history. The review of a repository around several
open projects closes with the last of them. Close Project hands the documents of the
project to `CommandContext::close_documents`, which asks once about all unsaved edits,
saves or discards them, closes the documents together and returns their `SavedTabs`. If the user
cancels or a save fails, nothing closes. A file that a review of another project shows
too loses only its tab.

Projects keeps the `SavedTabs` with the local state of the project on this computer, but
only while the project is closed; while it is open, the session of the window has its
tabs. `Shell::reopen_tabs` puts them behind the tabs that are open, each in its group. A
group that closed with the project opens again on its side. A restart uses the same code
for the tabs of the whole window.

### Crash recovery

While documents have unsaved edits, a second background writer keeps their
text in a recovery file of this session, `recovery-<pid>-<time>.json` in the
state directory. Documents expose their editing session through
`ViewProvider::session`; after each change the UI thread hands the writer
rope snapshots, which share storage with the editor's text. Copying, hashing
and writing happen on the writer thread, at most once per 500 ms while edits
keep arriving, and an explicit flush skips that wait. The file is replaced
atomically like the state file, created readable only by its owner, and
never touches the documents' own files. It holds at most 32 MiB, counting
each document's text, names and a fixed allowance; a document beyond that is
left out and reported once. The reader accepts six times that limit, because
JSON writes a control character in six bytes, and sets aside a file whose
documents together exceed the limit. Nothing is written until some text
needs protecting, and saving or discarding the last edits writes an empty
file. The ordinary state file has no size limit.

Each session holds an exclusive `flock` on its file's `.lock` companion, which
the operating system releases when the process ends. Only the legacy
`recovery.json` and generated `recovery-<pid>-<nanoseconds>.json` names count
as recovery files; anything else in the directory is never opened, moved or
deleted. At start the platform first takes the lock of every such file, or of
a lock whose file is missing, and only then looks: a file still locked by a
live session is not opened; a file it can lock was left by an interrupted
session and is taken over; a lock with no file is removed alone. An adopted
file keeps its own text until each document is resolved. Every snapshot says
for each adopted document whether to keep it, whether this snapshot's live
edits replace it, or whether the user saved or discarded it; the writer
rewrites the adopted file without a document only after writing the snapshot
that replaces or resolves it, so a pending, superseded or failed snapshot
never removes a copy. A restored document that leaves the workbench was
saved or explicitly discarded, because documents close only when clean or
after confirmed discard, so its copy goes; a rejected version stays. This
session's file holds only its own documents' edits, so adopting never pushes
a file past the limit. A stored baseline must have the writer's form of 64
lowercase hex digits; otherwise the file is set aside like a damaged one. Several instances can therefore share a state directory without
offering or replacing each other's text.

Each stored document records its kind, resource, text and the SHA-256 of the saved text
its edits started from. The workbench shows Restore and Discard in a modal dialog, and
Enter or Escape restores. Restore opens each document with a `SourceEvent::Recover`; the
source document installs the text as unsaved edits once its file has loaded, and the
session records that it accepted the text. A failure is named in Output, and the text is
kept for the next start; if its file leads elsewhere or is gone, a dialog offers to save
it to a new one. A file that already contains the text needs nothing. A file whose saved
text no longer matches the digest is restored as a disk conflict, and Save refuses until
Reload or Save As; later snapshots keep the original digest, so the conflict survives
another interruption. Stored text stays in the file until its document's session accepts
it, so a document that rejects it, or cannot open or edit, is offered again at the next
start. A damaged recovery file is moved aside; a newer one, or one that cannot be read,
is left untouched beside this session's own file.

## Process plugins

The process of a plugin runs in a work, `external::PluginProcess`, which starts it
with the first command. One request runs and four wait; more are refused at once.
One deadline covers waiting, start-up,
handshake, writing and the reply; writes go through a separate thread so a
plugin that stops reading cannot hang the work. Plugin output is bounded per
line and per buffer; anything but the reply to the current request is a
protocol violation. A timeout, exit or violation kills the process group and reaps
the process; the next request starts a new one. The end of the work kills it at
once. Processes that leave the group are not tracked.

## Bounded UI scheduling and native extensions

The shared inbox bounds admission to 256 callbacks. `try_post` never waits;
`post_blocking` applies backpressure on workers and refuses the creating UI
thread. Both return rejected work. Closing the platform wakes producers and
drops pending work outside the queue lock. Only the host receives queue-drain
and wakeup capabilities. Pumps start at most 32 callbacks within a 4 ms
scheduling window; individual callbacks must remain short and cannot be
preempted.

The workbench coalesces wakeups through a bounded channel and waits for a
GPUI next-frame callback between batches. A headless interaction regression
fills the queue and verifies pointer and keyboard input before it empties.
It simulates frame delivery explicitly, as GPUI's test platform has no native
frame loop. This is a functional scheduling test, not a performance result.

Native renderers declare a `NativeModel` and its event type, with checked type
erasure only at the registry boundary. `ViewContext` exposes scoped event,
focus and observation helpers, without exposing `Context<Workbench>`.
Renderers declare control IDs; snapshots reject missing or duplicate IDs.
The sample exercises pointer, Enter and Space through actual controls.
Commands register identity, title, handler and availability together through
`CommandDefinition`; availability is read while rendering and checked again
before execution.

Projects is divided into registry, discovery, action execution, navigation
and view adapters. The editor is divided into its commands, the source document
with its worker, and file watches. The workbench separates input/lifecycle, shell rendering
and content rendering. These are modules inside their existing crates, with
the same application entry points.

## System dialogs and reuse

The workbench uses GPUI's `prompt_for_paths` for directory selection. Linux uses
its existing desktop file chooser portal. The plugin requests a folder through
`FolderRequest`; confirmation supplies a directory to its command, cancellation
changes no project state, and errors are visible. No custom file browser is kept.
Save As uses the system save dialog. It may ask about replacing a file itself,
but not every portal does and the application cannot tell, so replacing a file
is always confirmed by the workbench too.
The source editor uses GPUI's editor component rather than implementing
text layout, selection, navigation or clipboard handling in the workbench.

## Debugging Rust

The platform's work `RunAdapter` runs a debug adapter beside the files, with the
same bounded Content-Length framing as the connection to a language server. The window
sends typed requests with the `Client` and hears typed responses and events. An adapter
gives a debugged program only the variables that it is told, so the work first tells
those of its own process. The Rust module owns adapter selection,
initialization, breakpoint synchronization and execution commands. GDB and
CodeLLDB use the same transport and have separate launch arguments.

Projects resolves Debug through the normal Run selection and workspace save
admission. Cargo compiles one binary or example with debug information.
The task runner collects its executable from the matching compiler artifact
and hands it to Rust only after the build completes successfully. The
launch retains the approved run configuration through saving, discovery
and building. Cancelled saves and stopped builds cannot start an adapter.

For **Debug Test**, Projects gives the selected Test Results case and the scope of its
suite to the provider, which answers with the target and the arguments. When suite names
collide, Cargo's reader of the output matches the executable in the suite header to
Cargo's artifact record. The cursor action uses rust-analyzer's runnable range,
package, target and test name. Both use the same save and task pipeline as
binary debugging. Cargo runs `test --no-run` with debug information enabled.
The artifact must belong to the requested package and target and be marked
as a test build. The adapter launches the reported executable from the package
directory, or the selected result's configured working directory, with a
single exact libtest filter. Documentation tests, custom harnesses and
module-wide debugging are outside this workflow.

On Linux, the Rust plugin lists live processes from procfs for the effective
user beside the files (`ListProcesses`). The workbench's filtered table dialog opens at
once and shows them when they are there. Submitting a
row checks its PID and start time before sending a typed attach request.
GDB resolves the executable by PID. A target can still exit before GDB
attaches. Permission errors preserve GDB's reason with ptrace guidance.
The stack view and output offer rebuild guidance when line
information is unavailable for the selected frame.

Editor sessions own the marks of breakpoints and move them with edits. A mark
that stays has an `anchor`, by which the Rust module finds what the breakpoint
does: its condition, how many times it is skipped, its message, and whether it is
off. The module keeps that with the lines in the local session state, by project
and source file, and treats verification and the current execution line as
temporary state of the adapter. A breakpoint that is put back where it was just
removed does what it did before. Each rule is sent only to an adapter that
supports it; else the Breakpoints pane says what is missing. The adapter
evaluates the expressions.

On a stop the Rust plugin requests threads and the stopped thread's stack.
The work leaves out sources of frames that are no files there, since a program can name
those of the computer that built it. The top frame opens in the existing editor when it
has a source and a line. Frame selection requests scopes, loads arguments and
locals, and reevaluates watches. Expanding a value uses its adapter
reference to request children. The adapter supplies value text, including
optimized-out markers. An aggregate with children can show its type
before expansion. The view labels empty scalar values and failed lookups as
unavailable. The plugin limits threads and frames to 256 each, a variable
branch to 128 children, and a frame to 2,048 variable rows and 12 levels of
expansion. The console retains up to 10,000 lines and joins fragments until
newline separately for each output stream. Lines display up to 2,048 bytes
of adapter text before truncation. Console expressions use
the adapter's expression context for the selected frame.

The connection generation rejects updates from an older session. Pending
inspection requests are removed on resume, stop or teardown. Changing the
selected thread drops the old stack requests, and changing the frame drops
scope, variable and evaluation requests. Reply matching uses request
sequence numbers because adapters may reuse frame and variable IDs.
Editing or removing a watch invalidates its outstanding evaluation.
While the program runs or the next values load, the panes keep what they showed
for up to 300 ms, so that a step replaces the values at once.

Stop requests a terminating disconnect for launched programs. Detach and
Stop both send a non-terminating disconnect for attached processes. The Linux
supervisor owns the adapter and its descendants, so the external target
remains outside its cleanup scope.
A failed protocol write closes the session with the write error. Stop has a
deadline, after which the adapter is killed. On Linux a per-launch
supervisor, which is RetroWork started once more, runs the adapter in a
private session and adopts orphaned descendants of that launch. It reaps those
that exit during the session and
kills and reaps survivors after disconnect, adapter exit or forced teardown,
including descendants that started their own process groups or sessions. A
worker waits for cleanup to finish. The supervisor reports the adapter's exit
status separately so the client can detect a closed protocol output stream
while the adapter is still running. The workflow covers one local session without
source mapping or terminal allocation.
