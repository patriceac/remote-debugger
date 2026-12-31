//! Real Windows pipes in a fresh loopback-only workspace. Never address a
//! running desktop, install a release or wake a receiver in these tests.
use rd_local_api::{Claim, Event, Instance, Request, run_connected};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

const ROOT: &str = "RD_NATIVE_API_FIXTURE";
const ID: &str = "39d70e7c-8789-4e56-9171-e51aba956920";
const WAIT: Duration = Duration::from_secs(8);

#[test]
fn cli_child() {
    let Ok(root) = env::var(ROOT) else { return };
    if env::var("RD_FIXTURE_ACTIVATE").as_deref() == Ok("panel") {
        Claim::open(Some(Path::new(&root)))
            .unwrap()
            .activate(true)
            .unwrap();
        return;
    }
    if env::var_os("RD_FIXTURE_ACTIVATE").is_some() {
        assert!(
            Instance::claim_loopback(Path::new(&root), false, |_| false)
                .unwrap()
                .is_none()
        );
        return;
    }
    let args: Vec<_> = [
        "cli",
        "connected",
        "--request",
        "-",
        "--cancel-on-stdin-close",
        "--loopback-only",
        "--data-root",
        &root,
    ]
    .into_iter()
    .map(String::from)
    .collect();
    std::process::exit(run_connected(&args, || {
        panic!("Lab must never wake desktop")
    }));
}

fn child(exe: &Path, root: &Path) -> Command {
    let mut command = Command::new(exe);
    command
        .args(["--exact", "cli_child", "--nocapture"])
        .env(ROOT, root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn call(exe: &Path, root: &Path, body: Value) -> (Child, ChildStdin) {
    let mut process = child(exe, root).spawn().unwrap();
    let mut input = process.stdin.take().unwrap();
    writeln!(input, "{body}").unwrap();
    (process, input)
}

fn complete((process, _input): (Child, ChildStdin)) -> Value {
    let result = process.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&result.stdout);
    let data: Value = stdout
        .lines()
        .find_map(|line| serde_json::from_str(line).ok())
        .unwrap_or_else(|| {
            panic!(
                "no CLI response: {stdout} {}",
                String::from_utf8_lossy(&result.stderr)
            )
        });
    assert_eq!(data["id"], ID);
    assert_eq!(result.status.success(), data["ok"]);
    data
}

fn request(queue: &Receiver<Event>) -> Request {
    let Event::Request(request) = queue.recv_timeout(WAIT).expect("No request from CLI") else {
        panic!("Unexpected activation")
    };
    request
}

fn isolated_root() -> PathBuf {
    let mut id = [0; 16];
    getrandom::fill(&mut id).unwrap();
    env::temp_dir().join(format!("rd-api-test-{:032x}", u128::from_be_bytes(id)))
}

#[test]
fn validates_peer_target_cancellation_and_workspace_activation() -> io::Result<()> {
    let root = isolated_root();
    let exe = env::current_exe()?;
    let (tx, rx) = mpsc::channel();
    let app = Instance::claim_loopback(&root, false, move |event| tx.send(event).is_ok())?.unwrap();
    let status = json!({"operation":"local.status","id":ID,"args":{},"timeoutSeconds":5});
    let pending = call(&exe, &root, status.clone());
    let req = request(&rx);
    assert!(!req.cancelled());
    assert_eq!(req.command.operation, "local.status");
    req.ok(json!({"version":"0.12.7","message":"é".repeat(70_000)}));
    let result = complete(pending);
    assert_eq!(result["rpcOk"], true);
    assert_eq!(result["targetId"], app.target_id());
    assert_eq!(result["data"]["message"].as_str().unwrap().len(), 140_000);

    let mut view = json!({"operation":"local.view", "id":ID, "args":{"view":"tray"},
        "targetId":format!("local-{}", "f".repeat(32)), "timeoutSeconds":5});
    let stale = complete(call(&exe, &root, view.clone()));
    assert_eq!(stale["error"], "target_changed");
    assert_eq!(stale["targetId"], view["targetId"]);
    assert!(stale["machine"].is_null() && stale["data"].is_null());
    assert!(rx.try_recv().is_err());
    view["targetId"] = app.target_id().into();
    let pending = call(&exe, &root, view.clone());
    let req = request(&rx);
    assert_eq!(req.command.view, "tray");
    req.fail("local_busy", "Fixture in use");
    assert_eq!(complete(pending)["error"], "local_busy");
    view["args"]["role"] = "controller".into();
    assert_eq!(
        complete(call(&exe, &root, view))["error"],
        "invalid_request"
    );
    assert!(rx.try_recv().is_err());

    let (process, input) = call(&exe, &root, status.clone());
    let req = request(&rx);
    drop(input);
    assert_eq!(process.wait_with_output()?.status.code(), Some(1));
    let start = Instant::now();
    while !req.cancelled() && start.elapsed() < WAIT {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(req.cancelled());
    assert!(
        child(&exe, &root)
            .env("RD_FIXTURE_ACTIVATE", "1")
            .output()?
            .status
            .success()
    );
    assert!(matches!(rx.recv_timeout(WAIT).unwrap(), Event::Activate));
    let pending = call(&exe, &root, status);
    request(&rx).ok(json!({"view":"tray"}));
    assert_eq!(complete(pending)["data"]["view"], "tray");
    assert!(rx.try_recv().is_err());
    Ok(())
}

#[test]
fn different_executable_path_cannot_dispatch() -> io::Result<()> {
    let root = isolated_root();
    let exe = env::current_exe()?;
    let second = exe
        .with_file_name(root.file_name().unwrap())
        .with_extension("exe");
    let mut copy = fs::File::create_new(&second)?;
    io::copy(&mut fs::File::open(&exe)?, &mut copy)?;
    drop(copy);
    let (tx, rx) = mpsc::channel();
    let app = Instance::claim_loopback(&root, false, move |event| tx.send(event).is_ok())?.unwrap();
    let output = complete(call(
        &second,
        &root,
        json!({"operation":"local.status","id":ID,"timeoutSeconds":3}),
    ));
    assert_eq!(output["ok"], false);
    assert!(rx.try_recv().is_err());
    drop(app);
    // A second installed path can restore a panel, but it may not send
    // commands even after a successful activation on that same pipe name.
    let (tx, rx) = mpsc::channel();
    let target = format!("local-{}", rd_local_api::identifier()?);
    let _panel =
        Claim::open(Some(&root))?.listen(Some(target), move |event| tx.send(event).is_ok())?;
    let activated = child(&second, &root)
        .env("RD_FIXTURE_ACTIVATE", "panel")
        .output()?;
    let result = complete(call(
        &second,
        &root,
        json!({"operation":"local.status","id":ID,"timeoutSeconds":3}),
    ));
    fs::remove_file(second)?;
    assert!(activated.status.success());
    assert!(matches!(rx.recv_timeout(WAIT).unwrap(), Event::Activate));
    assert_eq!(result["ok"], false);
    assert!(rx.try_recv().is_err());
    Ok(())
}
