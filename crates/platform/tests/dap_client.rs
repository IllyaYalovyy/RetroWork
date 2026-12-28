//! A scripted adapter checks framing, typed replies, recovery and cleanup.

use std::{fs, sync::mpsc, time::Duration};

use retrowork_host::task::ProcessSpec;
use retrowork_platform::{
    dap::{
        Client, Sendable, Update,
        events::Event,
        requests::{Command, InitializeArguments},
        responses::ResponseBody,
    },
    here,
};

const SCRIPT: &str = r#"
import json, sys
def receive():
    length = int(sys.stdin.buffer.readline().split(b':')[1])
    assert sys.stdin.buffer.readline() == b'\r\n'
    return json.loads(sys.stdin.buffer.read(length))
def send(message):
    body = json.dumps(message).encode()
    sys.stdout.buffer.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
    sys.stdout.buffer.flush()

request = receive()
assert request['type'] == 'request'
assert request['command'] == 'initialize'
assert request['arguments']['adapterID'] == 'test'
assert 'supportsRunInTerminalRequest' not in request['arguments']
send(dict(seq=1, type='response', command='initialize', request_seq=request['seq'],
          success=True, body={'supportsConfigurationDoneRequest':True}))
send(dict(seq=2, type='event', event='futureEvent', body={}))
send(dict(seq=3, type='event', event='initialized'))
raise SystemExit(27)
"#;

fn init(client: &Client) {
    let seq = client
        .request(Command::Initialize(InitializeArguments {
            adapter_id: "test".into(),
            ..Default::default()
        }))
        .unwrap();
    assert_eq!(seq, 1);
}

#[test]
fn a_scripted_adapter_answers_initialize_then_crashes_and_can_be_restarted() {
    let tmp = tempfile::tempdir().unwrap();
    let spec = ProcessSpec::new("python3", tmp.path()).args(["-c", SCRIPT]);
    for _ in 0..2 {
        let (send, receive) = mpsc::channel();
        let client = Client::start(&spec, move |event| {
            let _ = send.send(event);
        })
        .unwrap();
        let pid = client.pid();
        init(&client);
        let next = || receive.recv_timeout(Duration::from_secs(5)).unwrap();
        let Update::Message(message) = next() else {
            panic!("missing initialize response")
        };
        let Sendable::Response(response) = *message else {
            panic!("not a response")
        };
        assert_eq!(response.request_seq, 1);
        assert!(response.success);
        assert!(
            matches!(response.body, Some(ResponseBody::Initialize(capabilities))
            if capabilities.supports_configuration_done_request == Some(true))
        );
        assert!(
            matches!(next(), Update::Message(event) if matches!(*event, Sendable::Event(Event::Initialized)))
        );
        assert!(matches!(next(), Update::Closed(reason) if reason.contains("status 27")));
        assert!(fs::metadata(format!("/proc/{pid}")).is_err());
    }
}

#[test]
fn a_missing_adapter_and_a_broken_frame_have_distinct_reasons() {
    let tmp = tempfile::tempdir().unwrap();
    assert!(
        Client::start(
            &ProcessSpec::new("/nonexistent/debug-adapter", tmp.path()),
            |_| {}
        )
        .err()
        .unwrap()
        .contains("cannot start")
    );
    let (send, receive) = mpsc::channel();
    let spec =
        ProcessSpec::new("sh", tmp.path()).args(["-c", "printf 'bad framing\\n'; exec sleep 10"]);
    let client = Client::start(&spec, move |event| {
        let _ = send.send(event);
    })
    .unwrap();
    let pid = client.pid();
    assert!(
        matches!(receive.recv_timeout(Duration::from_secs(3)).unwrap(), Update::Closed(reason)
        if reason.contains("invalid adapter output"))
    );
    assert!(fs::metadata(format!("/proc/{pid}")).is_err());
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
    let tmp = tempfile::tempdir().unwrap();
    let script = r#"
import json, os, pathlib, signal, subprocess, sys, time
length = int(sys.stdin.buffer.readline().split(b':')[1])
assert sys.stdin.buffer.readline() == b'\r\n'
assert json.loads(sys.stdin.buffer.read(length))["command"] == "initialize"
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
body = json.dumps(dict(seq=1, type="event", event="process", body=dict(
    name="inferior", systemProcessId=child.pid, isLocalProcess=True, startMethod="process"))).encode()
sys.stdout.buffer.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
sys.stdout.buffer.flush()
if sys.argv[1] == "crash":
    os.kill(os.getpid(), signal.SIGKILL)
if sys.argv[1] == "force":
    time.sleep(30)
"#;
    let (send, receive) = mpsc::channel();
    let spec = ProcessSpec::new("python3", tmp.path()).args(["-c", script, mode]);
    let client = Client::start(&spec, move |event| {
        let _ = send.send(event);
    })
    .unwrap();
    init(&client);
    let Update::Message(event) = receive.recv_timeout(Duration::from_secs(5)).unwrap() else {
        panic!("missing process event");
    };
    let Sendable::Event(Event::Process(inferior)) = *event else {
        panic!("not a process event");
    };
    let pids = [
        client.pid().to_string(),
        fs::read_to_string(tmp.path().join("adapter")).unwrap(),
        inferior.system_process_id.unwrap().to_string(),
        fs::read_to_string(tmp.path().join("child")).unwrap(),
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
        drop(client);
        let elapsed = start.elapsed();
        resume
            .join()
            .unwrap()
            .expect("supervisor was killed before it could reap its tree");
        assert!(elapsed < CANCEL_GRACE, "drop blocked on debugger cleanup");
    }
    assert!(
        matches!(receive.recv_timeout(Duration::from_secs(5)).unwrap(), Update::Closed(reason)
        if reason.contains(expected))
    );
    for pid in pids {
        assert!(
            fs::metadata(format!("/proc/{pid}")).is_err(),
            "PID {pid} was not reaped"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn adopted_helpers_are_reaped_while_the_adapter_runs() {
    use std::{thread, time::Instant};

    let tmp = tempfile::tempdir().unwrap();
    let script = r#"
import json, os, subprocess, sys
def receive():
    size = int(sys.stdin.buffer.readline().split(b':')[1])
    assert sys.stdin.buffer.readline() == b'\r\n'
    return json.loads(sys.stdin.buffer.read(size))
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
body = json.dumps(dict(seq=1, type="event", event="initialized")).encode()
sys.stdout.buffer.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
sys.stdout.buffer.flush()
assert receive()["command"] == "threads"
sys.exit(29)
"#;
    let (send, receive) = mpsc::channel();
    let spec = ProcessSpec::new("python3", tmp.path()).args(["-c", script]);
    let client = Client::start(&spec, move |event| {
        let _ = send.send(event);
    })
    .unwrap();
    init(&client);
    assert!(matches!(
        receive.recv_timeout(Duration::from_secs(5)).unwrap(),
        Update::Message(_)
    ));
    let helpers = fs::read_to_string(tmp.path().join("helpers")).unwrap();
    assert_eq!(helpers.lines().count(), 8);
    let deadline = Instant::now() + Duration::from_secs(5);
    while helpers
        .lines()
        .any(|pid| fs::metadata(format!("/proc/{pid}")).is_ok())
    {
        assert!(
            Instant::now() < deadline,
            "adopted helpers were not reaped live"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let adapter = fs::read_to_string(tmp.path().join("adapter")).unwrap();
    assert!(fs::metadata(format!("/proc/{adapter}")).is_ok());
    client.request(Command::Threads).unwrap();
    assert!(
        matches!(receive.recv_timeout(Duration::from_secs(5)).unwrap(), Update::Closed(reason)
        if reason.contains("status 29"))
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_debugger_does_not_adopt_an_unrelated_tasks_orphan() {
    use std::io::{BufRead, BufReader};

    use retrowork_host::task::Process;

    let tmp = tempfile::tempdir().unwrap();
    let (send, receive) = mpsc::channel();
    let debugger = Client::start(
        &ProcessSpec::new("sleep", tmp.path()).args(["30"]),
        move |event| {
            let _ = send.send(event);
        },
    )
    .unwrap();
    let orphan = r#"setsid sh -c '
        echo $$
        n=0
        while [ ! -f release ] && [ "$n" -lt 100 ]; do
            sleep 0.05
            n=$((n+1))
        done' &"#;
    let (unrelated, _, output) = Process::start(
        &here(),
        &ProcessSpec::new("sh", tmp.path()).args(["-c", orphan]),
    )
    .unwrap();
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
    drop(debugger);
    assert!(matches!(
        receive.recv_timeout(Duration::from_secs(3)).unwrap(),
        Update::Closed(_)
    ));
    assert!(fs::metadata(format!("/proc/{}", pid.trim())).is_ok());
    fs::write(tmp.path().join("release"), "").unwrap();
    pid.clear();
    assert_eq!(output.read_line(&mut pid).unwrap(), 0);
}
