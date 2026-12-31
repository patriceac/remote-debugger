//! Offline MCP parity fixture. Echo one request without loading the client,
//! opening a connection or executing any requested operation.
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, OpenOptions},
    io::{self, BufRead, Write},
    process::ExitCode,
};

fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    let option = |key| args.windows(2).find(|p| p[0] == key).map(|p| p[1].as_str());
    let connection = env::var("REMOTE_DEBUGGER_CONNECTION")?;
    if !matches!(&args[..], [cli, verb, ..] if cli == "cli" && verb == "connected")
        || option("--connection") != Some(connection.as_str())
        || option("--request") != Some("-")
        || !args.iter().any(|a| a == "--cancel-on-stdin-close")
    {
        return Ok(ExitCode::from(2));
    }

    let mut input = io::stdin().lock();
    let mut line = String::new();
    input.read_line(&mut line)?;
    let request: Value = serde_json::from_str(&line)?;
    let op = request["operation"].as_str().ok_or("Missing operation")?;
    let log = env::var("MCP_TEST_LOG")?;
    let mut calls = OpenOptions::new().create(true).append(true).open(&log)?;
    writeln!(calls, "{op}")?;
    let args = &request["args"];
    if op == "command" && args["file"] == "wait-until-cancelled" {
        fs::write(format!("{log}.ready"), [])?;
        if input.read_line(&mut String::new())? == 0 {
            writeln!(calls, "eof")?;
        }
        return Ok(ExitCode::FAILURE);
    }

    let missing = op == "process.info" && args["pid"] == 99999;
    let target = match op {
        "reports" => "local-reports".to_owned(),
        op if op.starts_with("local.") => format!("local-{}", "a".repeat(32)),
        _ => format!("{}.{}", "A".repeat(64), "B".repeat(64)),
    };
    let reply = json!({
        "id": request["id"], "targetId": target, "machine": "FIXTURE",
        "ok": !missing, "rpcOk": !missing, "error": missing.then_some("not_connected"),
        "exitCode": if line.contains("nonzero") { 7 } else { 0 },
        "data": {"request": request, "data": "/9j/2Q==", "sessionId": "C".repeat(64),
            "frameId": "d".repeat(32), "applied": !line.contains("unconfirmed")}
    });
    println!("{reply}");
    Ok(ExitCode::from(u8::from(missing)))
}
