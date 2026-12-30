//! A scripted adapter checks framing, typed replies, recovery and cleanup.

use std::{
    fs,
    path::Path,
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
    time::Duration,
};

use retrowork_host::{
    errands::Errands,
    place::Place,
    task::ProcessSpec,
    work::{Handle, Told, Works},
};
use retrowork_platform::dap::{
    self, Order, RunAdapter, Said, Sendable,
    events::Event,
    requests::{Command, InitializeArguments, StackTraceArguments},
    responses::ResponseBody,
};

const RECEIVE: &str = r#"
import json, sys
def receive():
    length = int(sys.stdin.buffer.readline().split(b':')[1])
    assert sys.stdin.buffer.readline() == b'\r\n'
    return json.loads(sys.stdin.buffer.read(length))
def send(**message):
    body = json.dumps(message).encode()
    sys.stdout.buffer.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
    sys.stdout.buffer.flush()
"#;

/// An adapter with all that it says.
struct Adapter {
    place: Place,
    handle: Handle<Order>,
    said: Receiver<Told<Said, Result<String, String>>>,
    pid: String,
}

impl Adapter {
    fn start(spec: ProcessSpec) -> Result<Self, String> {
        let mut works = Works::default();
        retrowork_platform::works(&mut works);
        works.share(Errands(
            env!("CARGO_BIN_EXE_retrowork-platform-errands").into(),
        ));
        let place = Place::this_computer(works);
        let (tell, said) = mpsc::channel();
        let handle = place
            .start(
                RunAdapter(spec),
                Arc::new(move |told| tell.send(told).is_ok()),
            )
            .unwrap();
        match said.recv_timeout(Duration::from_secs(5)).unwrap() {
            Told::Event(Said::Started { pid, environment }) => {
                assert_eq!(environment.get("PATH"), std::env::var("PATH").ok().as_ref());
                Ok(Self {
                    place,
                    handle,
                    said,
                    pid: pid.to_string(),
                })
            }
            Told::Event(Said::Message(message)) => panic!("{message:?} came first"),
            Told::Ended(ended) => Err(ended.expect_err("an adapter that runs says so")),
        }
    }

    /// Starts `script` with Python, which can `receive` and `send` messages.
    fn run(folder: &Path, script: &str, args: &[&str]) -> Self {
        let script = format!("{RECEIVE}{script}");
        let spec = ProcessSpec::new("python3", folder).args(["-c", script.as_str()]);
        Self::start(spec.args(args.iter().copied())).unwrap()
    }

    fn ask(&self, seq: i64, command: Command) {
        let request = dap::request(seq, command).unwrap();
        assert!(self.handle.send(Order::Ask(request)));
    }

    fn initialize(&self) {
        let arguments = InitializeArguments {
            adapter_id: "test".into(),
            ..Default::default()
        };
        self.ask(1, Command::Initialize(arguments));
    }

    /// The next message that the window knows.
    fn message(&self) -> Sendable {
        loop {
            match self.said.recv_timeout(Duration::from_secs(5)).unwrap() {
                Told::Event(Said::Message(message)) => {
                    if let Some(message) = dap::message(message) {
                        return message;
                    }
                }
                other => panic!("{other:?} is no message"),
            }
        }
    }

    /// Why the connection closed.
    fn end(&self) -> String {
        match self.said.recv_timeout(Duration::from_secs(5)).unwrap() {
            Told::Ended(Ok(reason)) => reason,
            other => panic!("{other:?} is not the end"),
        }
    }
}

fn is_running(pid: &str) -> bool {
    Path::new("/proc").join(pid.trim()).exists()
}

#[test]
fn a_scripted_adapter_answers_initialize_then_crashes_and_can_be_restarted() {
    let folder = tempfile::tempdir().unwrap();
    let script = r#"
request = receive()
assert request['type'] == 'request'
assert request['command'] == 'initialize'
assert request['arguments']['adapterID'] == 'test'
assert 'supportsRunInTerminalRequest' not in request['arguments']
send(seq=1, type='response', command='initialize', request_seq=request['seq'],
     success=True, body={'supportsConfigurationDoneRequest':True})
send(seq=2, type='event', event='futureEvent', body={})
send(seq=3, type='event', event='initialized')
request = receive()
assert request['command'] == 'configurationDone'
assert 'arguments' not in request
raise SystemExit(27)
"#;
    for _ in 0..2 {
        let adapter = Adapter::run(folder.path(), script, &[]);
        adapter.initialize();
        adapter.ask(2, Command::ConfigurationDone);
        let Sendable::Response(response) = adapter.message() else {
            panic!("not a response")
        };
        assert_eq!(response.request_seq, 1);
        assert!(response.success);
        assert!(
            matches!(response.body, Some(ResponseBody::Initialize(capabilities))
            if capabilities.supports_configuration_done_request == Some(true))
        );
        let event = adapter.message();
        assert!(matches!(event, Sendable::Event(Event::Initialized)));
        let reason = adapter.end();
        assert!(reason.contains("status 27"), "{reason}");
        assert!(!is_running(&adapter.pid));
    }
}

#[test]
fn a_missing_adapter_and_a_broken_frame_have_distinct_reasons() {
    let folder = tempfile::tempdir().unwrap();
    let missing = ProcessSpec::new("/nonexistent/debug-adapter", folder.path());
    let reason = Adapter::start(missing).err().unwrap();
    assert!(reason.contains("cannot start"), "{reason}");

    let broken = "printf 'bad framing\\n'; exec sleep 10";
    let broken = ProcessSpec::new("sh", folder.path()).args(["-c", broken]);
    let adapter = Adapter::start(broken).unwrap();
    let reason = adapter.end();
    assert!(reason.contains("invalid adapter output"), "{reason}");
    assert!(!is_running(&adapter.pid));
}

/// A program can name sources of the computer that built it.
#[test]
fn a_stack_names_only_sources_that_are_there() {
    let folder = tempfile::tempdir().unwrap();
    let there = folder.path().join("there.rs");
    fs::write(&there, "").unwrap();
    let script = r#"
request = receive()
frames = [dict(id=1, name='f', line=1, column=1, source=dict(name='s', path=path))
          for path in [sys.argv[1], 'there.rs', '', '/rustc/0123/library/core.rs']]
frames.append(dict(id=2, name='g', line=0, column=0))
send(seq=1, type='response', command='stackTrace', request_seq=request['seq'],
     success=True, body=dict(stackFrames=frames))
"#;
    let there = there.to_str().unwrap();
    let adapter = Adapter::run(folder.path(), script, &[there]);
    adapter.ask(1, Command::StackTrace(StackTraceArguments::default()));
    let Sendable::Response(response) = adapter.message() else {
        panic!("not a response")
    };
    let Some(ResponseBody::StackTrace(stack)) = response.body else {
        panic!("not a stack")
    };
    let sources: Vec<_> = (stack.stack_frames.into_iter())
        .map(|frame| frame.source.map(|source| source.path))
        .collect();
    let known = |path: &str| Some(Some(path.to_owned()));
    let expected = [
        known(there),
        known("there.rs"),
        Some(None),
        Some(None),
        None,
    ];
    assert_eq!(sources, expected);
}

/// What the user asked for last still reaches an adapter when the window closes.
#[test]
fn an_adapter_ends_by_itself_after_the_window_let_go() {
    let folder = tempfile::tempdir().unwrap();
    let script = r#"
from pathlib import Path
while (request := receive())['command'] != 'disconnect':
    pass
Path('disconnected').write_text('by itself')
"#;
    let adapter = Adapter::run(folder.path(), script, &[]);
    adapter.initialize();
    adapter.ask(2, Command::Disconnect(Default::default()));
    drop(adapter.handle);
    assert!(adapter.place.close(Duration::from_secs(5)));
    let left = fs::read_to_string(folder.path().join("disconnected")).unwrap();
    assert_eq!(left, "by itself");
    assert!(!is_running(&adapter.pid));
}

#[cfg(target_os = "linux")]
#[test]
fn an_immediate_crash_reaps_a_separate_inferior_and_its_child() {
    separate_tree("crash", "signal 9");
}

#[cfg(target_os = "linux")]
#[test]
fn an_exited_inferior_leaves_its_child_owned_by_the_session() {
    separate_tree("exit-first", "status 0");
}

#[cfg(target_os = "linux")]
#[test]
fn forced_teardown_keeps_its_supervisor_past_the_grace_period() {
    separate_tree("force", "closed its output");
}

#[cfg(target_os = "linux")]
fn separate_tree(mode: &str, expected: &str) {
    let folder = tempfile::tempdir().unwrap();
    let script = r#"
import os, pathlib, signal, subprocess, time
assert receive()["command"] == "initialize"
leader_exits = sys.argv[1] == "exit-first"
child = subprocess.Popen([sys.executable, "-c", """
import pathlib, subprocess, sys, time
child = subprocess.Popen(["sleep", "30"], stdin=subprocess.DEVNULL)
pathlib.Path("child.tmp").write_text(str(child.pid))
pathlib.Path("child.tmp").rename("child")
if sys.argv[1] == "wait":
    time.sleep(30)
""", "exit" if leader_exits else "wait"], start_new_session=True,
                         stdin=subprocess.DEVNULL)
pathlib.Path("adapter").write_text(str(os.getpid()))
if leader_exits:
    child.wait()
else:
    while not pathlib.Path("child").exists():
        time.sleep(0.01)
send(seq=1, type="event", event="process", body=dict(
    name="inferior", systemProcessId=child.pid, isLocalProcess=True, startMethod="process"))
if sys.argv[1] == "crash":
    os.kill(os.getpid(), signal.SIGKILL)
if sys.argv[1] == "force":
    time.sleep(30)
"#;
    let adapter = Adapter::run(folder.path(), script, &[mode]);
    adapter.initialize();
    let Sendable::Event(Event::Process(inferior)) = adapter.message() else {
        panic!("not a process event");
    };
    let pids = [
        adapter.pid.clone(),
        fs::read_to_string(folder.path().join("adapter")).unwrap(),
        inferior.system_process_id.unwrap().to_string(),
        fs::read_to_string(folder.path().join("child")).unwrap(),
    ];
    if mode == "force" {
        use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};
        use std::{thread, time::Instant};

        use retrowork_host::task::CANCEL_GRACE;

        // Delay the owner deterministically while its two descendant levels are live.
        let pid = Pid::from_raw(pids[0].parse().unwrap()).unwrap();
        let supervisor = pidfd_open(pid, PidfdFlags::empty()).unwrap();
        pidfd_send_signal(&supervisor, Signal::STOP).unwrap();
        let resume = thread::spawn(move || {
            thread::sleep(CANCEL_GRACE + Duration::from_millis(250));
            pidfd_send_signal(&supervisor, Signal::CONT)
        });
        let start = Instant::now();
        assert!(adapter.handle.send(Order::Kill));
        let elapsed = start.elapsed();
        resume
            .join()
            .unwrap()
            .expect("supervisor was killed before it could reap its tree");
        assert!(elapsed < CANCEL_GRACE, "the window waited for the cleanup");
    }
    let reason = adapter.end();
    assert!(reason.contains(expected), "{reason}");
    for pid in pids {
        assert!(!is_running(&pid), "PID {pid} was not reaped");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn adopted_helpers_are_reaped_while_the_adapter_runs() {
    use std::{thread, time::Instant};

    let folder = tempfile::tempdir().unwrap();
    let script = r#"
import os, subprocess
receive()
helpers = subprocess.check_output([sys.executable, "-c", """
import subprocess
for _ in range(8):
    print(subprocess.Popen(["sleep", "0.2"], stdout=subprocess.DEVNULL).pid)
"""])
with open("helpers", "wb") as output:
    output.write(helpers)
with open("adapter", "w") as output:
    output.write(str(os.getpid()))
send(seq=1, type="event", event="initialized")
assert receive()["command"] == "threads"
sys.exit(29)
"#;
    let adapter = Adapter::run(folder.path(), script, &[]);
    adapter.initialize();
    adapter.message();
    let helpers = fs::read_to_string(folder.path().join("helpers")).unwrap();
    assert_eq!(helpers.lines().count(), 8);
    let deadline = Instant::now() + Duration::from_secs(5);
    while helpers.lines().any(is_running) {
        assert!(
            Instant::now() < deadline,
            "adopted helpers were not reaped live"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let pid = fs::read_to_string(folder.path().join("adapter")).unwrap();
    assert!(is_running(&pid));
    adapter.ask(2, Command::Threads);
    let reason = adapter.end();
    assert!(reason.contains("status 29"), "{reason}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_debugger_does_not_adopt_an_unrelated_tasks_orphan() {
    use std::io::{BufRead, BufReader};

    use retrowork_host::task::Process;

    let folder = tempfile::tempdir().unwrap();
    let sleeps = ProcessSpec::new("sleep", folder.path()).args(["30"]);
    let debugger = Adapter::start(sleeps).unwrap();
    let orphan = r#"setsid sh -c '
        echo $$
        n=0
        while [ ! -f release ] && [ "$n" -lt 100 ]; do
            sleep 0.05
            n=$((n+1))
        done' &"#;
    let orphan = ProcessSpec::new("sh", folder.path()).args(["-c", orphan]);
    let (unrelated, _, output) = Process::start(&debugger.place, &orphan).unwrap();
    let mut output = BufReader::new(output);
    let mut pid = String::new();
    output.read_line(&mut pid).unwrap();
    assert!(unrelated.wait(Duration::from_secs(3)).is_some());
    unrelated.kill();
    let status = fs::read_to_string(format!("/proc/{}/stat", pid.trim())).unwrap();
    let parent: u32 = status
        .rsplit_once(") ")
        .unwrap()
        .1
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(parent, std::process::id());
    assert!(debugger.handle.send(Order::Kill));
    debugger.end();
    assert!(is_running(&pid));
    fs::write(folder.path().join("release"), "").unwrap();
    pid.clear();
    assert_eq!(output.read_line(&mut pid).unwrap(), 0);
}
