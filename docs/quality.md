# Quality gates

Performance testing is suspended until exclusive host access is available. `bash scripts/check.sh` runs the other gates. The manual runner preserves the existing budgets.

`bash scripts/check.sh` runs every gate in order and stops at the first failure. There
is no CI; the gate is run locally. A missing tool, display or driver fails
its step with an installation hint.

| Step | Command | Fails when |
|---|---|---|
| Disk space | `scripts/prune-target.sh` | fewer than 100 GiB are free after stale build output is removed |
| Build prerequisites | `scripts/prereqs.sh build` | a compiler, a Rust target for the helpers, OpenSSH, Podman, Ninja, `pkg-config` module, rustfmt, Clippy or cargo-nextest is missing |
| Formatting | `cargo fmt --all -- --check` | any file is not formatted |
| Lints | `cargo clippy --workspace --all-targets -- -D warnings` | any warning |
| Helper as it is installed | `cargo clippy -p retrowork-helper --target aarch64-unknown-linux-musl -- -D warnings` | it does not compile, for example because a work uses something that only a window has, or Clippy warns |
| API documentation | `cargo doc --workspace --no-deps` with `scripts/rustdoc-check.sh` as rustdoc, which writes no pages | broken intra-doc links or other rustdoc warnings |
| Choice | `retrowork-choose` | nothing can tell which tests the change can break. The UI tests that it can break run right after this, all others at their usual place |
| Tests | `cargo test`, `cargo nextest run` | any unit, contract, process-plugin, headless GPUI or source-rule test fails. The headless GPUI tests reach the files and programs of their projects through a connection |
| UI prerequisites | `scripts/check.sh`, `scripts/prereqs.sh ui` | Xvfb is missing or does not start, or no Vulkan driver |
| Native E2E | Up to four parallel `retrowork-e2e --shard INDEX/COUNT` workers on separate Xvfb displays, first with the chosen scenarios and later with the others, then `retrowork-e2e --only installed-application` when the install script, an application crate, the sample plugin, that scenario or a Cargo manifest changed | a worker or scenario fails |
| Line coverage | `scripts/test-coverage.sh` and `scripts/coverage.sh` | A test or a gate control fails, cargo-llvm-cov or cargo-nextest is missing, or aggregate line coverage is below 90% in either measured scope |
| Performance (manual, suspended) | `retrowork-perf` (release) | a metric is over budget, unmeasured or unbudgeted, or the slow-plugin control is not rejected |

The full gate keeps its whole output in `target/check.log` and the quick check in
`target/check-fast.log`. Both exit with the status of the check.

Full and fast runs share `target/`, so each takes the lock `target/check.lock`
before writing anything there. A second run in the same checkout waits up to 10
seconds, then fails. The lock is released when the run and every process it
started have exited.

## The quick check

`bash scripts/check.sh --fast` answers for one change, before a review. It runs all static
checks and then only the tests that the change can break. It stops at the first failure and
goes from what is closest to the change to what is farthest:

1. the source rules and the tests of the packages that changed;
2. the headless and then the native UI tests that check these packages;
3. the tests of the packages that depend on them, directly or through others;
4. the installed application, when something changed that goes into the installation.

It does not measure coverage, so it is no substitute for the full gate.

`retrowork-choose` makes the choice from the files that differ from main: commits of the
branch, edits and new files. A manifest in which only a version changed does not count.

| What changed | What runs |
|---|---|
| a package | its tests, those of all packages that depend on it, and the UI tests that name it |
| only the tests of a plugin | these tests, and those of Git when it is the made-up build tool of the Projects tests, which Git's tests use too |
| platform, host, workbench or the application | in addition all UI tests, since all go through them |
| a package that no UI test names | in addition all UI tests |
| a UI scenario, or a module of the headless suite | that scenario or module |
| another file of the test kit | all UI tests |
| documentation, performance budgets | the source rules |
| anything else, such as a fixture, a script or a dependency; or nothing at all | everything |

Each scenario names the packages it uses in the registry, and `HEADLESS_TESTS` there does
it for the other headless tests. A UI test that uses a view, a document, a setting or a
command of a package that it does not name fails and says which name is missing, so the quick
check cannot leave it out unnoticed. What a package does without any of these, such as an
answer of the assistant, has to be named by hand. A module of the headless suite that is
missing there runs for each change to a package. A name that no package has fails the check.

The log says what was chosen and why. The pictures and reports of the chosen native
scenarios are in `target/e2e`, as after the full gate; the last line says so. When the check
takes more than five minutes, the log names the packages that depend on the changed ones.

Times on the gate host on 2026-12-29, after a change of one line and with everything else
built. For the first six the columns give when the tests of the changed package, the headless
and the native UI tests were through, counted from the start:

| Changed | Its tests | Headless | Native | All |
|---|---|---|---|---|
| `rust`, with 4 packages that depend on it | 192 s | 250 s | 291 s | **358 s** |
| `language-server`, with 5 | 117 s | 186 s | 213 s | **388 s** |
| `cargo`, with 5 | 113 s | 173 s | 241 s | **411 s** |
| `projects`, with 16 | 165 s | 262 s | 363 s | **612 s** |
| `editor`, with 17 | 131 s | 253 s | 355 s | **646 s** |
| `platform`, with 22 | 210 s | 340 s | 441 s | **754 s** |
| `external-sample` | | | | **864 s** |
| `assistant` | | | | 217 s |
| `comments` | | | | 207 s |
| `suggestions` | | | | 195 s |
| `comments-view` | | | | 173 s |
| `file-finder`, `line-tests` | | | | 166 s |
| `test-writer` | | | | 159 s |
| `logs` | | | | 156 s |
| `terminal` | | | | 153 s |
| `terminal-view` | | | | 143 s |
| `remote` | | | | 137 s |
| `local-history`, `ninja` | | | | 130 s |
| `log-stats` | | | | 126 s |

The times in bold are above the aim of five minutes. The check is not cut short for them,
since it would then leave out tests that the change can break. The time of `external-sample`
is the optimized build of the application, because only the installed application uses it.
The host and the workbench were not timed; like the platform, they run all UI tests.

## Size of `target/`

Cargo never removes build output of old configurations, so `target/` once grew to 1.1 TB. `scripts/prune-target.sh`
keeps it bounded in three ways:

- The first step of the gate deletes Cargo unit folders, incremental caches
  and artifact runs (end-to-end evidence, performance reports, fixture builds)
  that were not used for two days, and fails with a message when fewer than
  100 GiB are free on the disk.
- A full gate then marks the start of its run. The disk is mounted with
  `relatime`, which records a read only when the access time is not later than
  the change time, so the script first sets the permissions of each unit's
  fingerprint to what they are, which counts as a change, to make the next
  read visible.
- At the end of a passing full gate, when `target/` is above **100 GiB**, the
  script deletes the units the run did not read, then the least recently
  written incremental caches until `target/` is below the limit. Units the gate
  used are never deleted, so the next gate does not recompile them; a deleted
  incremental cache only slows the next compile of that crate. Fast runs and
  failed gates never sweep, because they do not use every configuration.
  Test programs that only the quick check uses are deleted as well; it builds those that it
  needs again.

After a passing full gate `target/` holds at most 100 GiB (more only if the
units of one gate alone are larger). The gate prints the retained size in its
last lines (`target/ retains ...`). The last full gate before this limit
retained 111 GiB.

## Code rules

`crates/testkit/tests/source_rules.rs` checks the whole workspace text:

- **Documentation of public declarations.** The compiler's `missing_docs`
  lint (workspace level `warn`, an error under the gate's Clippy and rustdoc
  steps) requires docs on every reachable public item, field and variant, and
  every crate root.
- **Self-contained comments.** No comment refers to documents, design
  records, milestones, tickets or task identifiers, and none contains TODO,
  FIXME or XXX. This is a text search over Rust, TOML and shell files.
- **Files and programs.** Every crate root denies the two Clippy lints that refuse
  direct use of files and programs (`clippy.toml`). `retrowork-host`, which offers the
  way to them, the test kit and the sample of another program are left out.
- **License.** The Apache-2.0 license file and manifest license are present.

These checks catch omissions. They do not show that any comment is accurate,
clear or worth keeping; that, and the clarity of crate-private code, is
reviewed by hand.

## Line coverage

The local check requires at least 90% aggregate line coverage in each scope.

- All twenty-one measured packages are `retrowork-host`, `retrowork-helper`, `retrowork-platform`,
  `retrowork-editor`, `retrowork-logs`, `retrowork-log-stats`,
  `retrowork-projects`, `retrowork-git`, `retrowork-assistant`, `retrowork-suggestions`,
  `retrowork-test-writer`, `retrowork-line-tests`, `retrowork-comments`,
  `retrowork-local-history`, `retrowork-file-finder`, `retrowork-remote`, `retrowork-cargo`,
  `retrowork-ninja`, `retrowork-language-server`, `retrowork-rust` and
  `retrowork-terminal`.
- The required seven packages are `retrowork-host`, `retrowork-platform`,
  `retrowork-projects`, `retrowork-git`, `retrowork-cargo`, `retrowork-logs` and
  `retrowork-log-stats`. Git was a part of Projects and is still required.

Each percentage is the sum of covered lines divided by the sum of measured
lines in that scope. A scope at exactly 90% meets its floor. The gate tests
both independent failures and the exact boundary with controlled inputs.

Cargo-llvm-cov builds the twenty-one packages' unit and integration tests and
`cargo-nextest` runs each of them once, in a process of its own and as many at a time as
there are processors. The build in `target/llvm-cov-target` is kept between runs, so only
what changed is built again. The report reads every program in that folder, so the script
first deletes the ones that Cargo did not name in this run: they are of older sources. When a
test kills a program that is just writing its counts, these are left out, which can
only lower the percentages. The Cargo tests run real `cargo` on fixture copies with
coverage instrumentation disabled for fixture builds. The workbench, demo and test kit
are outside both line-coverage scopes and have separate UI and control checks.

`target/coverage/summary.txt` records both percentages, line counts, package
lists and the per-file report. `target/coverage/lcov.info` records individual
line hits.

## Performance

`retrowork-perf` refuses to run in a debug build. It uses deterministic
workloads: the sample packages, and a generated 200,000-record log (fixed
seed, about 14 MB). Warm-up runs are discarded. Each metric is reported as a
distribution (count, min, p50, p90, max, mean, every sample) in
`target/perf/report.json`, together with the machine, kernel, compiler,
display, the GPU adapter the window reported (`renderer`), the Vulkan driver
manifests installed (which does not show which one is used), the load
average and the workload parameters.

| Metric | Measures |
|---|---|
| `startup_to_ready_window` | process start until the window exists, has focus, and a painted frame reports elements |
| `rss_idle`, `rss_large_log`, `peak_rss_large_log` | resident memory after startup, with the large log open, and its peak |
| `large_log_open` | XTEST click in Sources until a painted frame shows 200,000 records |
| `large_log_filter` | XTEST filter shortcut until a painted frame shows the filtered table, both directions |
| `click_to_semantic_state`, `key_to_semantic_state` | XTEST click on a tab or a shortcut until a painted frame shows the change, large log open |
| `observation_round_trip` | one automation snapshot request |
| `log_parse_200k`, `log_filter_200k` | parsing and filtering without a window |
| `platform_build` | resolving and activating every module and package |
| `plugin_cold_start`, `plugin_round_trip` | process plugin request with 5,000 records, cold and warm |
| `project_discovery_40_units` | `cargo metadata` of a generated 40-package workspace and parsing it, no window |
| `project_open_to_tree` | XTEST Enter in the project field until a painted frame shows all 40 packages |
| `task_output_100k_lines` | the task runner streaming 100,000 lines through the Cargo provider's interpretation, no window |
| `rust_typing_indexing`, `rust_typing_warm` | XTEST `w` until the Rust editor reports the exact changed source line and caret column |
| `rust_completion_indexing`, `rust_completion_warm` | XTEST Ctrl+Space until the caret list shows the exact `retrowork_perf_answer` candidate at the original probe source and caret |

**What the window timings mean.** Each starts when the X input is sent and
ends when the automation socket, polled every millisecond, reports the
expected state. That state comes from the elements the workbench registers
while GPUI paints them into the scene. The timings therefore include X server
processing, event handling, layout, painting into the scene, the polling
interval and at least one observation round trip, and they exclude GPU work
and presentation. They are neither the latency a user sees nor a bound on it.

**What the budgets are.** Each budget in `perf/budgets.toml` records its
basis. The original regression limits are about 1.5 to 2 times the worst
value from three runs on a shared laptop (load average 7.5 to 17 on 8 CPUs).
The Rust editor limits are predeclared acceptance ceilings. Update budgets
by hand with new evidence in the `basis` field. Product latency and startup
targets need presentation-level measurement.

The negative control measures a process plugin that sleeps 300 ms before
every reply against the `plugin_round_trip` budget; the gate fails unless it
is rejected. Unit tests in `crates/testkit/src/perf.rs` check that any
exceeded limit, missing sample, missing budget or unit mismatch fails.

The project metrics were added with the Cargo workflow from three runs on
2026-11-18 (load average 26.5, 9.2 and 7.3); the earlier budgets were not
changed. Real Cargo builds are not timed: their cost belongs to Cargo and
the fixture, not to RetroWork.

### Rust editor measurements

Run these commands only for an explicitly authorized exclusive-host run. Use
the native UI prerequisites from [Testing](testing.md) and an installed
Cargo toolchain with rust-analyzer and Rust standard library sources.

```bash
cargo build --release --locked -p retrowork-demo -p retrowork-plugin-sample
cargo run --release --locked -p retrowork-testkit --bin retrowork-perf
```

The Rust fixture has 40 packages and 2,040 Rust files. Each package has 48
generated modules and the completion probe uses one local path dependency.
The report includes the measured fixture byte count, workspace Cargo, rustc
and rust-analyzer versions, and the renderer for the Rust window. It also
records host load, CPU count, memory, kernel, display and build profile.
The Rust workload requires the resolved analyzer's standard library sources
and an identified window adapter before collecting samples.

The fixture enables rust-analyzer cache priming for its test instance. For
each action, the runner discards the first cycle and records ten cycles.
Every cycle restarts rust-analyzer with the open probe and waits for its
reported `Indexing` phase. Each restart gets a single measured input while
indexing. The status and the ordered work-done and input events must prove
that indexing was active at dispatch. It may finish before the result frame.
The new process resets analyzer caches and uses the host's existing disk caches.

After indexing, the runner restores the probe by undoing typing or hiding
Refactoring and refocusing the original prefix. One warm-up action on that
same server is discarded before the warm measurement. Each warm dispatch
requires 250 ms of reported readiness without a work-done transition and
the result frame must still report readiness. A missing phase, key event,
expected result or sample fails the run. The first recorded sample for each
metric saves its exact semantic frames and ordered events alongside a
screenshot taken after the endpoint in `target/perf/rust-editor`.

The four Rust limits are acceptance ceilings chosen before the exclusive-host
run. Typing uses the existing keyboard response envelope with a larger
outlier allowance during indexing. Completion adds time for cross-crate
analysis and rendering the Refactoring view, with extra headroom during
indexing. Compare the indexing and warm distributions in
`target/perf/report.json` and inspect the recorded phases and rendering
conditions when explaining a slow sample. The numbers include observation
overhead and stop at the painted frame.

Not measured yet: presented-frame latency, frame times while scrolling,
Build in Output while a tool floods it in the window, rendering cost on a
software Vulkan driver, cold-cache startup, and anything on macOS or
Windows.
