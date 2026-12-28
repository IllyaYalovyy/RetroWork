//! Adversarial tests of the process-plugin host against real child processes.
//!
//! Each plugin here is a small shell script, so every failure mode is a real
//! OS process misbehaving, not a mock. Request numbers count from 1 per host,
//! which lets a script answer without parsing JSON.
#![cfg(unix)]

use std::{
    cell::Cell,
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    time::{Duration, Instant},
};

use retrowork_host::{
    place::Place,
    work::{Handle, Told, Works},
};
use retrowork_platform::{
    CommandId, ModuleId, ModuleState, Package, Platform,
    external::{Effect, Invoke, MAX_QUEUED_REQUESTS, PluginError, PluginProcess, Reply},
    here,
    test_support::write_script,
};
use serde_json::{Value, json};

const READY: &str = r#"echo '{"type":"ready","protocol":0,"plugin":"test.plugin"}'"#;

/// Answers every request with one output line `reply <n>`.
fn answering(extra_setup: &str, before_reply: &str) -> String {
    format!(
        r#"{extra_setup}
read hello
{READY}
while read line; do
  n=$(printf '%s' "$line" | sed 's/.*"request":\([0-9]*\).*/\1/')
  {before_reply}
  echo "{{\"type\":\"result\",\"request\":$n,\"effects\":[{{\"type\":\"output\",\"lines\":[\"reply $n\"]}}]}}"
done
"#
    )
}

/// Creates an executable script.
fn script(directory: &Path, name: &str, body: &str) -> PathBuf {
    let path = directory.join(name);
    write_script(&path, body);
    path
}

/// A plugin that runs, and who waits for its replies.
struct Plugin {
    process: Handle<Invoke>,
    asked: Arc<Mutex<HashMap<u64, Sender<Outcome>>>>,
    /// Nothing the plugin tells is taken while a test holds it.
    gate: Arc<Mutex<()>>,
    next: Cell<u64>,
}

fn host(program: PathBuf, timeout_ms: u64) -> Plugin {
    let mut works = Works::default();
    retrowork_platform::works(&mut works);
    let process = PluginProcess {
        plugin: ModuleId::literal("test.plugin"),
        program,
        timeout: Duration::from_millis(timeout_ms),
    };
    let asked = Arc::<Mutex<HashMap<u64, Sender<Outcome>>>>::default();
    let gate = Arc::<Mutex<()>>::default();
    let (waiting, passed) = (Arc::clone(&asked), Arc::clone(&gate));
    let told = move |told| {
        let _passed = passed.lock().unwrap();
        match told {
            Told::Event(Reply { request, result }) => {
                let waits = waiting.lock().unwrap().remove(&request).unwrap();
                let _ = waits.send(result);
            }
            Told::Ended(_) => waiting.lock().unwrap().clear(),
        }
        true
    };
    let place = Place::this_computer(works);
    Plugin {
        process: place.start(process, Arc::new(told)).unwrap(),
        asked,
        gate,
        next: Cell::new(1),
    }
}

/// Four times what a pipe holds, so writing it blocks until someone reads.
const MORE_THAN_A_PIPE: usize = 256 * 1024;

type Outcome = Result<Vec<Effect>, PluginError>;

fn submit(plugin: &Plugin, context: Value) -> Receiver<Outcome> {
    let (sender, receiver) = mpsc::channel();
    let request = plugin.next.replace(plugin.next.get() + 1);
    plugin.asked.lock().unwrap().insert(request, sender);
    assert!(plugin.process.send(Invoke {
        request,
        command: CommandId::literal("test.run"),
        context,
    }));
    receiver
}

fn outcome(receiver: &Receiver<Outcome>) -> Outcome {
    receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("the host must always report an outcome")
}

fn reply(n: u32) -> Outcome {
    Ok(vec![Effect::Output {
        lines: vec![format!("reply {n}")],
    }])
}

/// Polls `condition` until it holds; fails the test after `limit`.
fn wait_until(what: &str, limit: Duration, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + limit;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn pids(file: &Path) -> Vec<u32> {
    fs::read_to_string(file)
        .unwrap_or_default()
        .split_inclusive('\n')
        .filter(|line| line.ends_with('\n'))
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

fn is_running(pid: u32) -> bool {
    // A killed but unreaped process still has a /proc entry, so this also
    // proves the host reaped it.
    Path::new(&format!("/proc/{pid}")).exists()
}

fn assert_stopped(pid_file: &Path) {
    let pids = pids(pid_file);
    assert!(!pids.is_empty(), "the plugin never started");
    for pid in pids {
        wait_until(
            &format!("plugin process {pid} is gone"),
            Duration::from_secs(3),
            || !is_running(pid),
        );
    }
}

#[test]
fn requests_are_answered_in_order_by_one_process() {
    let directory = tempfile::tempdir().unwrap();
    let pid_file = directory.path().join("pids");
    let program = script(
        directory.path(),
        "plugin",
        &answering(&format!("echo $$ >> {}", pid_file.display()), ""),
    );
    let host = host(program, 5000);
    for n in 1..=3 {
        assert_eq!(outcome(&submit(&host, json!({}))), reply(n));
    }
    assert_eq!(pids(&pid_file).len(), 1, "the process is reused");
    drop(host);
    assert_stopped(&pid_file);
}

#[test]
fn plugin_that_never_replies_times_out_and_is_killed() {
    let directory = tempfile::tempdir().unwrap();
    let pid_file = directory.path().join("pids");
    let program = script(
        directory.path(),
        "plugin",
        &format!(
            "echo $$ >> {}\nread hello\n{READY}\nexec sleep 60\n",
            pid_file.display()
        ),
    );
    let host = host(program, 300);
    let started = Instant::now();
    assert_eq!(
        outcome(&submit(&host, json!({}))),
        Err(PluginError::Timeout(Duration::from_millis(300)))
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    assert_stopped(&pid_file);
}

#[test]
fn plugin_that_stops_reading_its_input_cannot_hang_the_host() {
    let directory = tempfile::tempdir().unwrap();
    let pid_file = directory.path().join("pids");
    let program = script(
        directory.path(),
        "plugin",
        &format!(
            "echo $$ >> {}\nread hello\n{READY}\nexec sleep 60\n",
            pid_file.display()
        ),
    );
    let host = host(program, 400);
    let context = json!({ "padding": "x".repeat(MORE_THAN_A_PIPE) });
    let started = Instant::now();
    assert_eq!(
        outcome(&submit(&host, context)),
        Err(PluginError::Timeout(Duration::from_millis(400)))
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "a blocked write must respect the deadline, took {:?}",
        started.elapsed()
    );
    assert_stopped(&pid_file);

    // The host is usable again with a fresh process.
    let second = outcome(&submit(&host, json!({})));
    assert_eq!(
        second,
        Err(PluginError::Timeout(Duration::from_millis(400)))
    );
    assert_eq!(pids(&pid_file).len(), 2);
}

#[test]
fn overload_is_refused_at_once_and_time_in_the_queue_counts_against_the_deadline() {
    let directory = tempfile::tempdir().unwrap();
    let seen = directory.path().join("seen");
    let pid_file = directory.path().join("pids");
    let program = script(
        directory.path(),
        "plugin",
        &answering(
            &format!("echo $$ >> {}", pid_file.display()),
            &format!("echo $n >> {}; sleep 0.5", seen.display()),
        ),
    );
    let host = host(program, 1300);

    let first = submit(&host, json!({}));
    // Wait until the first request is in flight so the queue is empty.
    wait_until(
        "the plugin received request 1",
        Duration::from_secs(5),
        || fs::read_to_string(&seen).is_ok_and(|text| text.contains('1')),
    );
    let queued: Vec<_> = (0..MAX_QUEUED_REQUESTS)
        .map(|_| submit(&host, json!({})))
        .collect();
    let refused_at = Instant::now();
    let refused: Vec<_> = (0..3).map(|_| submit(&host, json!({}))).collect();
    for receiver in &refused {
        assert_eq!(outcome(receiver), Err(PluginError::Busy));
    }
    assert!(refused_at.elapsed() < Duration::from_millis(200));

    assert_eq!(outcome(&first), reply(1));
    let outcomes: Vec<Outcome> = queued.iter().map(outcome).collect();
    // 0.5 s per request against a 1.3 s budget: the queue cannot drain.
    assert_eq!(outcomes[0], reply(2), "{outcomes:?}");
    let timeout = Err(PluginError::Timeout(Duration::from_millis(1300)));
    assert_eq!(outcomes[2..], [timeout.clone(), timeout], "{outcomes:?}");
    // Expired requests were never handed to the plugin.
    let handed_over = fs::read_to_string(&seen).unwrap().lines().count();
    assert!(handed_over <= 3, "plugin saw {handed_over} requests");
}

#[test]
fn flood_of_unsolicited_output_is_fatal_and_does_not_accumulate() {
    let directory = tempfile::tempdir().unwrap();
    let pid_file = directory.path().join("pids");
    let program = script(
        directory.path(),
        "plugin",
        &format!(
            "echo $$ >> {}\nread hello\n{READY}\nwhile :; do echo '{{\"type\":\"result\",\"request\":999,\"effects\":[]}}'; done\n",
            pid_file.display()
        ),
    );
    let host = host(program, 2000);
    let started = Instant::now();
    let result = outcome(&submit(&host, json!({})));
    assert!(
        matches!(&result, Err(PluginError::Protocol(_))),
        "{result:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_stopped(&pid_file);
}

#[test]
fn endless_line_without_a_newline_is_cut_off() {
    let directory = tempfile::tempdir().unwrap();
    let pid_file = directory.path().join("pids");
    let program = script(
        directory.path(),
        "plugin",
        &format!(
            "echo $$ >> {}\nread hello\n{READY}\nread request\nexec tr '\\0' 'x' < /dev/zero\n",
            pid_file.display()
        ),
    );
    let host = host(program, 5000);
    let result = outcome(&submit(&host, json!({})));
    assert!(
        matches!(&result, Err(PluginError::Protocol(message)) if message.contains("longer than")),
        "{result:?}"
    );
    assert_stopped(&pid_file);
}

#[test]
fn dropping_the_host_stops_a_plugin_that_is_mid_request() {
    let directory = tempfile::tempdir().unwrap();
    let pid_file = directory.path().join("pids");
    let program = script(
        directory.path(),
        "plugin",
        &format!(
            "read hello\n{READY}\nread request\necho $$ >> {}\nexec sleep 60\n",
            pid_file.display()
        ),
    );
    let host = host(program, 60_000);
    let in_flight = submit(&host, json!({}));
    let queued = submit(&host, json!({}));
    wait_until("the request is in flight", Duration::from_secs(5), || {
        !pids(&pid_file).is_empty()
    });

    let started = Instant::now();
    drop(host);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "shutdown must not wait for the plugin, took {:?}",
        started.elapsed()
    );
    assert_stopped(&pid_file);
    for forgotten in [in_flight, queued] {
        let ended = forgotten.recv_timeout(Duration::from_secs(3));
        assert_eq!(ended, Err(RecvTimeoutError::Disconnected));
    }
    assert_eq!(
        pids(&pid_file).len(),
        1,
        "no process is started after shutdown"
    );
}

#[test]
fn crash_is_reported_and_the_next_request_gets_a_fresh_process() {
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("crashed-once");
    let program = script(
        directory.path(),
        "plugin",
        &format!(
            "if [ ! -e {marker} ]; then\n  touch {marker}\n  read hello\n  {READY}\n  read request\n  exit 3\nfi\n{}",
            answering("", ""),
            marker = marker.display()
        ),
    );
    let host = host(program, 5000);
    assert_eq!(outcome(&submit(&host, json!({}))), Err(PluginError::Exited));
    assert_eq!(outcome(&submit(&host, json!({}))), reply(2));
}

#[cfg(target_os = "linux")]
mod helpers {
    use super::*;
    use retrowork_host::task::{Process, ProcessSpec};
    use retrowork_platform::{external::READ_BUFFER_MESSAGES, here};
    use rustix::{
        fd::OwnedFd,
        fs::{Mode, OFlags, open},
        io::ioctl_fionread,
        process::{Pid, PidfdFlags, Signal, getpgid, pidfd_open, pidfd_send_signal},
    };

    const LIMIT: Duration = Duration::from_secs(3);

    /// The first launch leaves both protocol pipes open in a helper. Later
    /// launches answer normally so a retry can demonstrate a fresh session.
    fn fixture(after_reply: &str) -> String {
        format!(
            r#"
cd "${{0%/*}}" || exit 1
echo $$ >> launches
if [ ! -e helper ]; then
    read hello
    {READY}
    read request
    exec 3<&0
    sleep 60 <&3 3<&- &
    # A subshell writes the record, so the leader's own stdout stays on the
    # protocol pipe while the test inspects it.
    (echo $! > helper)
    echo '{{"type":"result","request":1,"effects":[{{"type":"output","lines":["reply 1"]}}]}}'
    {after_reply}
    wait
    exit
fi
{}"#,
            answering("", "")
        )
    }

    /// A pidfd makes fallback cleanup safe even if the helper PID is reused.
    struct Helper {
        leader: Pid,
        pid: Pid,
        cleanup: OwnedFd,
        pipes: [PathBuf; 2],
    }

    impl Helper {
        fn observe(directory: &Path) -> Self {
            let helper_file = directory.join("helper");
            wait_until("the plugin recorded the helper", LIMIT, || {
                !pids(&helper_file).is_empty()
            });
            let as_pid = |pid| Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
            let pid = as_pid(pids(&helper_file)[0]);
            let cleanup = pidfd_open(pid, PidfdFlags::empty()).unwrap();
            let leader = as_pid(pids(&directory.join("launches"))[0]);
            let mut helper = Self {
                leader,
                pid,
                cleanup,
                pipes: Default::default(),
            };
            assert_eq!(getpgid(Some(pid)), Ok(leader));
            assert_eq!(getpgid(Some(leader)), Ok(leader));
            helper.pipes = [0, 1].map(|fd| {
                let pipe =
                    fs::read_link(format!("/proc/{}/fd/{fd}", leader.as_raw_nonzero())).unwrap();
                assert!(pipe.to_string_lossy().starts_with("pipe:["));
                wait_until("the helper inherited the protocol pipe", LIMIT, || {
                    fs::read_link(helper.fd_path(fd)).is_ok_and(|target| target == pipe)
                });
                pipe
            });
            helper
        }

        fn fd_path(&self, fd: u8) -> String {
            format!("/proc/{}/fd/{fd}", self.pid.as_raw_nonzero())
        }

        fn pipe_bytes(&self, fd: u8) -> rustix::io::Result<u64> {
            open(
                self.fd_path(fd),
                OFlags::RDONLY | OFlags::NONBLOCK,
                Mode::empty(),
            )
            .and_then(ioctl_fionread)
        }

        /// The fixture has stopped reading, so data in stdin establishes that
        /// the writer reached the pipe. Large requests cannot fit in it.
        fn wait_for_input(&self) {
            wait_until("the writer reached the inherited pipe", LIMIT, || {
                self.pipe_bytes(0).is_ok_and(|bytes| bytes > 0)
            });
        }

        fn crash_leader(&self) {
            let leader = pidfd_open(self.leader, PidfdFlags::empty()).unwrap();
            pidfd_send_signal(&leader, Signal::KILL).unwrap();
        }

        fn assert_stopped(&self) {
            self.assert_ended();
            wait_until("both host pipe ends closed", LIMIT, || {
                !fs::read_dir("/proc/self/fd")
                    .unwrap()
                    .flatten()
                    .any(|fd| fs::read_link(fd.path()).is_ok_and(|pipe| self.pipes.contains(&pipe)))
            });
        }

        fn assert_ended(&self) {
            wait_until("the helper stopped", LIMIT, || {
                // A zombie holds no pipes. The system reaps orphaned helpers.
                match fs::read_to_string(format!("/proc/{}/stat", self.pid.as_raw_nonzero())) {
                    Ok(stat) => stat
                        .rsplit_once(") ")
                        .is_some_and(|(_, fields)| fields.starts_with(['Z', 'X'])),
                    Err(error) => error.kind() == std::io::ErrorKind::NotFound,
                }
            });
            wait_until("the host reaped the leader", LIMIT, || {
                !is_running(self.leader.as_raw_nonzero().get().unsigned_abs())
            });
        }
    }

    impl Drop for Helper {
        fn drop(&mut self) {
            let _ = pidfd_send_signal(&self.cleanup, Signal::KILL);
        }
    }

    /// A separate running group must survive plugin cleanup.
    fn unrelated(directory: &Path) -> Process {
        let (process, _, _) =
            Process::start(&here(), &ProcessSpec::new("sleep", directory).args(["60"])).unwrap();
        process
    }

    fn failure_then_retry(timeout_ms: u64, crash: bool) {
        let directory = tempfile::tempdir().unwrap();
        let program = script(directory.path(), "plugin", &fixture(""));
        let unrelated = unrelated(directory.path());
        let host = host(program, timeout_ms);
        let launches = directory.path().join("launches");
        assert!(pids(&launches).is_empty());

        let warmup = submit(&host, json!({}));
        let helper = Helper::observe(directory.path());
        assert_eq!(outcome(&warmup), reply(1));
        let pending = submit(&host, json!({ "padding": "x".repeat(MORE_THAN_A_PIPE) }));
        helper.wait_for_input();
        if crash {
            helper.crash_leader();
            assert_eq!(
                pending.recv_timeout(LIMIT).unwrap(),
                Err(PluginError::Exited)
            );
        } else {
            assert_eq!(
                outcome(&pending),
                Err(PluginError::Timeout(Duration::from_millis(timeout_ms)))
            );
        }
        helper.assert_stopped();
        assert_eq!(pids(&launches).len(), 1);
        assert_eq!(outcome(&submit(&host, json!({}))), reply(3));
        assert_eq!(pids(&launches).len(), 2);
        assert_eq!(unrelated.wait(Duration::ZERO), None);
    }

    #[test]
    fn timeout_stops_the_helper_and_the_next_invocation_restarts() {
        failure_then_retry(2000, false);
    }

    #[test]
    fn leader_exit_stops_the_helper_without_waiting_for_the_deadline() {
        failure_then_retry(30_000, true);
    }

    #[test]
    fn idle_leader_exit_closes_both_pipes_before_the_next_invocation() {
        let directory = tempfile::tempdir().unwrap();
        let program = script(directory.path(), "plugin", &fixture(""));
        let unrelated = unrelated(directory.path());
        let host = host(program, 30_000);
        let warmup = submit(&host, json!({}));
        let helper = Helper::observe(directory.path());
        assert_eq!(outcome(&warmup), reply(1));

        helper.crash_leader();
        helper.assert_stopped();
        let launches = directory.path().join("launches");
        assert_eq!(pids(&launches).len(), 1);
        assert_eq!(outcome(&submit(&host, json!({}))), reply(2));
        assert_eq!(pids(&launches).len(), 2);
        assert_eq!(unrelated.wait(Duration::ZERO), None);
    }

    #[test]
    fn leader_exit_stops_the_helper_with_a_full_reader_queue_and_blocked_delivery() {
        let directory = tempfile::tempdir().unwrap();
        // Each extra line exceeds the reader's buffer. If the extra line
        // beyond channel capacity has been read, the earlier lines filled it.
        let flood = format!(
            r#"line='{}'
i=0
while [ "$i" -le {READ_BUFFER_MESSAGES} ]; do
    printf '%s\n' "$line"
    i=$((i+1))
done
touch flooded"#,
            "x".repeat(32 * 1024)
        );
        let program = script(directory.path(), "plugin", &fixture(&flood));
        let unrelated = unrelated(directory.path());
        let host = host(program, 30_000);
        let held = host.gate.lock().unwrap();
        let warmup = submit(&host, json!({}));
        let helper = Helper::observe(directory.path());
        wait_until("the reader queue is full", LIMIT, || {
            directory.path().join("flooded").is_file() && helper.pipe_bytes(1) == Ok(0)
        });

        helper.crash_leader();
        helper.assert_ended();
        assert_eq!(pids(&directory.path().join("launches")).len(), 1);
        drop(held);
        assert_eq!(outcome(&warmup), reply(1));
        helper.assert_stopped();
        assert_eq!(outcome(&submit(&host, json!({}))), reply(2));
        assert_eq!(unrelated.wait(Duration::ZERO), None);
    }

    #[test]
    fn platform_shutdown_stops_a_package_even_while_its_commands_are_registered() {
        let directory = tempfile::tempdir().unwrap();
        let unrelated = unrelated(directory.path());
        let mut platform = platform(package(directory.path(), &fixture(""), 30_000));
        let command = CommandId::literal("test.run");
        platform.execute(&command, None).unwrap();
        let helper = Helper::observe(directory.path());
        assert!(platform.wait(LIMIT));
        assert_eq!(platform.pump(), 1);
        assert_eq!(output(&platform), ["reply 1"]);
        platform.execute(&command, None).unwrap();
        helper.wait_for_input();

        let shutdown = platform
            .begin_shutdown()
            .expect("the package provides a cleanup worker");
        let (finished, joined) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let _ = finished.send(shutdown.shutdown(LIMIT));
        });
        joined.recv_timeout(LIMIT).unwrap().unwrap();
        waiter.join().unwrap();
        helper.assert_stopped();
        assert_eq!(pids(&directory.path().join("launches")).len(), 1);
        assert_eq!(unrelated.wait(Duration::ZERO), None);

        let mut restarted =
            super::platform(Package::load(here().files(), directory.path()).unwrap());
        restarted.execute(&command, None).unwrap();
        assert!(restarted.wait(LIMIT));
        assert_eq!(restarted.pump(), 1);
        assert_eq!(output(&restarted), ["reply 1"]);
        assert_eq!(pids(&directory.path().join("launches")).len(), 2);
    }
}

#[test]
fn error_reported_by_the_plugin_keeps_the_process() {
    let directory = tempfile::tempdir().unwrap();
    let pid_file = directory.path().join("pids");
    let program = script(
        directory.path(),
        "plugin",
        &format!(
            "echo $$ >> {}\nread hello\n{READY}\nn=0\nwhile read line; do n=$((n+1)); echo \"{{\\\"type\\\":\\\"error\\\",\\\"request\\\":$n,\\\"message\\\":\\\"no log open\\\"}}\"; done\n",
            pid_file.display()
        ),
    );
    let host = host(program, 5000);
    for _ in 0..2 {
        assert_eq!(
            outcome(&submit(&host, json!({}))),
            Err(PluginError::Reported("no log open".into()))
        );
    }
    assert_eq!(pids(&pid_file).len(), 1);
}

#[test]
fn wrong_identity_and_missing_executable_are_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let program = script(
        directory.path(),
        "plugin",
        "read hello\necho '{\"type\":\"ready\",\"protocol\":0,\"plugin\":\"someone.else\"}'\nexec sleep 60\n",
    );
    let result = outcome(&submit(&host(program, 5000), json!({})));
    assert!(
        matches!(&result, Err(PluginError::Protocol(message)) if message.contains("someone.else")),
        "{result:?}"
    );

    let missing = host(directory.path().join("not-there"), 5000);
    let result = outcome(&submit(&missing, json!({})));
    assert!(
        matches!(result, Err(PluginError::Spawn { .. })),
        "{result:?}"
    );
}

fn package(directory: &Path, plugin_body: &str, timeout_ms: u64) -> Package {
    script(directory, "plugin.sh", plugin_body);
    manifest(directory, timeout_ms);
    Package::load(here().files(), directory).unwrap()
}

/// A platform with `package`, which has nothing left to do from its start.
fn platform(package: Package) -> Platform {
    let mut platform = Platform::builder().module(package).build();
    platform.settle(Duration::from_secs(10));
    platform
}

/// Describes a package whose program is `plugin.sh`.
fn manifest(directory: &Path, timeout_ms: u64) {
    fs::write(
        directory.join("package.toml"),
        format!(
            r#"
            id = "test.plugin"
            name = "Test Plugin"
            version = "0.1.0"
            kind = "process"
            requires-api = "^0.1"

            [process]
            command = "plugin.sh"
            timeout-ms = {timeout_ms}

            [[command]]
            id = "test.run"
            title = "Run Test"

            [[menu-item]]
            menu = "tools"
            id = "run-test"
            title = "Run Test"
            command = "test.run"
        "#
        ),
    )
    .unwrap();
}

fn output(platform: &Platform) -> Vec<String> {
    platform
        .shell()
        .output()
        .lines()
        .iter()
        .map(|line| line.text.clone())
        .collect()
}

#[test]
fn package_command_runs_off_the_ui_thread_and_its_effects_arrive_through_the_inbox() {
    let directory = tempfile::tempdir().unwrap();
    let mut platform = platform(package(directory.path(), &answering("", ""), 400));
    assert_eq!(platform.modules()[1].state, ModuleState::Active);

    let command = CommandId::literal("test.run");
    platform.execute(&command, None).unwrap();
    // Executing returns before the plugin has answered.
    assert_eq!(platform.shell().status(), "Running Run Test…");
    assert!(output(&platform).is_empty());

    assert!(platform.wait(Duration::from_secs(5)));
    assert_eq!(platform.pump(), 1);
    assert_eq!(output(&platform), ["reply 1"]);
    assert_eq!(
        platform
            .shell()
            .active_view(retrowork_platform::ViewLocation::Bottom)
            .map(|view| view.as_str()),
        Some("output")
    );
}

#[test]
fn package_command_failure_is_shown_to_the_user() {
    let directory = tempfile::tempdir().unwrap();
    let mut platform = platform(package(
        directory.path(),
        &format!("read hello\n{READY}\nexec sleep 60\n"),
        400,
    ));
    platform
        .execute(&CommandId::literal("test.run"), None)
        .unwrap();
    assert!(platform.wait(Duration::from_secs(5)));
    platform.pump();
    let output = output(&platform);
    assert_eq!(output.len(), 1);
    assert!(
        output[0].starts_with("Run Test failed (plugin `test.plugin`): no reply within 400ms"),
        "{output:?}"
    );
    assert_eq!(platform.shell().status(), output[0]);
    let failures = platform
        .shell()
        .trace()
        .since(0)
        .into_iter()
        .filter(|event| event.kind == "plugin.failed")
        .count();
    assert_eq!(failures, 1);
}

#[test]
fn package_with_a_missing_executable_is_rejected_with_the_reason() {
    let directory = tempfile::tempdir().unwrap();
    manifest(directory.path(), 400);
    let package = Package::load(here().files(), directory.path()).unwrap();
    let platform = Platform::builder().module(package).build();
    let ModuleState::Rejected(reason) = &platform.modules()[1].state else {
        panic!("the package must be rejected");
    };
    assert!(reason.to_string().contains("plugin.sh"), "{reason}");
    // Nothing of the package is visible.
    assert!(
        platform
            .contributions()
            .command(&CommandId::literal("test.run"))
            .is_none()
    );
    assert!(
        platform
            .contributions()
            .menu_items(&retrowork_platform::MenuId::literal("tools"))
            .is_empty()
    );
}
