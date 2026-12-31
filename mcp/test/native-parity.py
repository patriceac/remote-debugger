"""Black-box MCP contract test. Uses an offline echo program in place of RD."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time
import uuid

root = Path(__file__).resolve().parents[2]
local = "local-" + "a" * 32
remote = "A" * 64 + "." + "B" * 64
viewer = dict(sessionId="C" * 64)
frame = dict(**viewer, frameId="d" * 32)
layout = str(uuid.uuid4())
paths = dict(localPath=r"C:\test space\été.txt", remotePath="folder/été.txt")
cases = {
    "local_status": {}, "local_view": dict(view="tray"), "local_devices": {},
    "local_connect": dict(deviceId="D" * 64), "local_end_support": dict(**viewer, role="controller"),
    "local_viewer_frame": viewer, "local_viewer_click": dict(**frame, x=10, y=0),
    "local_viewer_key": dict(**frame, key="space"),
    "remote_reports": {}, "remote_status": {}, "remote_system": {}, "remote_processes": {},
    "remote_process_info": dict(pid=42), "remote_file_info": dict(path="file"),
    "remote_run": dict(file="echo", arguments=["", "é ☃ 🚀", "a\nb"]),
    "remote_upload": paths, "remote_download": paths, "remote_screenshot": {},
    "remote_android_tap": dict(layoutId=layout, x=1, y=2),
    "remote_android_swipe": dict(layoutId=layout, x=1, y=2, endX=0, endY=3),
    "remote_android_gesture": dict(layoutId=layout, strokes=[dict(duration=99, points=[[1, 2]])]),
    "remote_android_text": dict(text="À bientôt 🏔"), "remote_android_key": dict(key="home"),
}


def check(proc, log):
    def rpc(method, params, notify=False):
        message = dict(jsonrpc="2.0", method=method, params=params)
        if not notify:
            message["id"] = str(uuid.uuid4())
        proc.stdin.write(json.dumps(message, ensure_ascii=False) + "\n")
        proc.stdin.flush()
        if not notify:
            reply = json.loads(proc.stdout.readline())
            assert reply["id"] == message["id"] and reply["jsonrpc"] == "2.0", reply
            return reply["result"]

    def call(name, **args):
        return rpc("tools/call", dict(name=name, arguments=args))

    version = "2025-06-18"
    hello = rpc("initialize", dict(protocolVersion=version, capabilities={}, clientInfo=dict(name="offline", version="1")))
    assert hello["protocolVersion"] == version and "tools" in hello["capabilities"]
    rpc("notifications/initialized", {}, notify=True)
    assert rpc("ping", {}) == {}
    tools = rpc("tools/list", {})["tools"]
    assert len(tools) == len(cases) and {t["name"] for t in tools} == cases.keys()
    digest = hashlib.sha256(json.dumps(sorted(tools, key=lambda t: t["name"]), sort_keys=True).encode()).hexdigest()
    # Canonical schemas, descriptions and annotations with the Windows PID limit from 9923e5d.
    assert digest == "f96d6597354812e48649c5ef318e80aefac7209df2828cdf8534d1805cd63fbe", digest
    assert not log.exists()
    for name, args in cases.items():
        target = {} if name in ("local_status", "remote_status", "remote_reports") else {
            "targetId": local if name.startswith("local_") else remote}
        result = call(name, **target, **args)
        assert not result["isError"], (name, result)
        reply = result["structuredContent"]
        assert json.loads(result["content"][0]["text"]) == reply
        uuid.UUID(reply["id"])
        op = "local." + name[6:] if name.startswith("local_") else name[7:].replace("_", ".")
        if op == "run":
            op = "command"
        if name == "remote_screenshot":
            args = dict(monitor=0, maxWidth=1920, quality=80)
        if op in ("android.tap", "android.swipe", "android.gesture"):
            duration = {"android.tap": 80, "android.swipe": 300, "android.gesture": 99}[op]
            points = [[1, 2], [0, 3]] if op == "android.swipe" else [[1, 2]]
            args = dict(layoutId=layout, strokes=[dict(duration=duration, start=0, points=points)])
            op = "android.touch"
        assert reply["data"]["request"] == dict(id=reply["id"], operation=op, args=args,
            timeoutSeconds=90 if name == "local_connect" else 60, **target), (name, reply)
        if name in ("local_viewer_frame", "remote_screenshot"):
            assert result["content"][1] == dict(type="image", mimeType="image/jpeg", data="/9j/2Q==")
            assert "data" not in reply["data"]
    for name, args in [
        ("remote_system", dict(targetId=local)), ("local_devices", dict(targetId=remote)),
        ("remote_status", dict(timeoutSeconds=301)), ("local_status", dict(extra=1)),
        ("remote_run", dict(targetId=remote, file="a\0b", arguments=[])),
        ("remote_android_tap", dict(targetId=remote, x=1, y=2)),
    ]:
        assert call(name, **args)["isError"], name
    assert len(log.read_text().splitlines()) == len(cases), "Invalid or duplicate dispatch"
    for name, args, expected in [
        ("remote_system", dict(targetId="E" * 64 + "." + "F" * 64), "invalid_reply"),
        ("remote_run", dict(targetId=remote, file="nonzero", arguments=[]), "command_failed"),
        ("remote_android_text", dict(targetId=remote, text="unconfirmed"), "input_rejected"),
        ("remote_process_info", dict(targetId=remote, pid=99999), "not_connected"),
        ("local_viewer_frame", dict(targetId=local, sessionId="E" * 64), "invalid_reply"),
    ]:
        rid = str(uuid.uuid4())
        result = call(name, requestId=rid, **args)
        reply = result["structuredContent"]
        assert result["isError"] and reply["error"] == expected and reply["id"] == rid, result
        if name == "local_viewer_frame":
            assert reply["data"] is None and len(result["content"]) == 1
    assert len(log.read_text().splitlines()) == len(cases) + 5
    # Cancel only after the subprocess sees the request. Its stdin must close before
    # the next tool can run, and the original operation must never be replayed.
    params = dict(name="remote_run", arguments=dict(targetId=remote, file="wait-until-cancelled", arguments=[]))
    proc.stdin.write(json.dumps(dict(jsonrpc="2.0", id=77, method="tools/call", params=params)) + "\n")
    proc.stdin.flush()
    deadline = time.monotonic() + 5
    while not Path(str(log) + ".ready").exists():
        assert time.monotonic() < deadline, "Test subprocess did not start"
        time.sleep(0.01)
    rpc("notifications/cancelled", dict(requestId=77), notify=True)
    reply = json.loads(proc.stdout.readline())
    assert reply["id"] == 77 and reply["result"]["structuredContent"]["error"] == "cancelled", reply
    assert not call("local_status")["isError"]
    assert log.read_text().splitlines()[len(cases) + 5:] == ["command", "eof", "local.status"]


with tempfile.TemporaryDirectory(dir=root / "artifacts") as tmp:
    fixture = Path(tmp) / "offline cli.exe"
    log = Path(tmp) / "calls.txt"
    rust = root / "artifacts/rust"
    cargo = rust / "cargo/bin/cargo.exe"
    build_env = os.environ.copy()
    if cargo.is_file():
        build_env.update(CARGO_HOME=str(rust / "cargo"), RUSTUP_HOME=str(rust / "rustup"),
                         PATH=str(cargo.parent) + os.pathsep + os.environ["PATH"])
    else:
        cargo = "cargo.exe"
    subprocess.run([cargo, "build", "--release", "--locked", "--offline",
                    "--manifest-path", root / "src/native/mcp/Cargo.toml",
                    "--example", "native-cli", "--target-dir", tmp], env=build_env, check=True)
    (Path(tmp) / "release/examples/native-cli.exe").rename(fixture)
    env = dict(os.environ, REMOTE_DEBUGGER_EXE=str(fixture), MCP_TEST_LOG=str(log),
               REMOTE_DEBUGGER_CONNECTION=str(Path(tmp) / "unused connection"))
    command = sys.argv[1:] or [root / "artifacts/mcp/RemoteDebugger.Mcp.exe"]
    with subprocess.Popen(command, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, encoding="utf-8") as p:
        timer = threading.Timer(45, p.kill)
        timer.start()
        try:
            check(p, log)
            p.stdin.close()
            assert p.wait(timeout=5) == 0
        finally:
            timer.cancel()
            if p.poll() is None:
                p.kill()
print(f"Passed all {len(cases)} tools, 11 failure cases, cancellation and no-replay checks offline")
