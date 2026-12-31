mod client;
mod tools;

use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env,
    io::{self, BufRead, Read, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

const PROTOCOLS: &[&str] = &[
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
    "2024-10-07",
];
const MAX_LINE: u64 = 8 * 1024 * 1024;
type Pending = Arc<Mutex<HashMap<Value, Arc<AtomicBool>>>>;

fn request_id() -> String {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("Windows random source unavailable");
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    let hex = format!("{:032x}", u128::from_be_bytes(bytes));
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

fn respond(message: Value) -> io::Result<()> {
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &message)?;
    output.write_all(b"\n")?;
    output.flush()
}

fn error(id: &Value, code: i32, message: &str) -> io::Result<()> {
    respond(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}))
}

fn success(id: &Value, result: Value) -> io::Result<()> {
    respond(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

fn initialize(params: &Value) -> Value {
    let version = params["protocolVersion"]
        .as_str()
        .filter(|v| PROTOCOLS.contains(v))
        .unwrap_or(PROTOCOLS[0]);
    json!({
        "protocolVersion": version,
        "capabilities":{"tools":{"listChanged":true}},
        "serverInfo":{"name":"remote-debugger","version":env!("CARGO_PKG_VERSION")},
        "instructions":include_str!("instructions.txt").trim()
    })
}

struct Job {
    id: Value,
    request: Value,
    cancelled: Arc<AtomicBool>,
}

// Keep stdin responsive to cancellation and ping, but serialize actions against
// the desktop. A request never moves to a different target after it is queued.
fn dispatch(
    input: impl BufRead,
    queue: mpsc::SyncSender<Job>,
    pending: &Pending,
) -> io::Result<()> {
    let mut input = input;
    loop {
        let mut line = Vec::new();
        if input
            .by_ref()
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut line)?
            == 0
        {
            return Ok(());
        }
        if line.len() as u64 > MAX_LINE {
            if line.last() != Some(&b'\n') {
                input.skip_until(b'\n')?;
            }
            error(&Value::Null, -32600, "Request exceeds 8 MiB")?;
            continue;
        }
        let Ok(msg) = serde_json::from_slice::<Value>(&line) else {
            error(&Value::Null, -32700, "Parse error")?;
            continue;
        };
        let id = &msg["id"];
        let params = &msg["params"];
        if msg["jsonrpc"] != "2.0" || !msg["method"].is_string() {
            error(&Value::Null, -32600, "Invalid request")?;
            continue;
        }
        if msg.get("id").is_none() {
            if msg["method"] == "notifications/cancelled"
                && let Some(flag) = pending.lock().unwrap().get(&params["requestId"])
            {
                flag.store(true, Ordering::Release);
            }
            continue;
        }
        if !id.is_string() && !id.is_i64() && !id.is_u64() {
            error(&Value::Null, -32600, "Invalid request id")?;
            continue;
        }
        match msg["method"].as_str().unwrap() {
            "initialize" => success(id, initialize(params))?,
            "ping" => success(id, json!({}))?,
            "tools/list" => success(id, json!({"tools":tools::list()}))?,
            "tools/call" => {
                let name = params["name"].as_str().unwrap_or_default();
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let request = match tools::request(name, args, &request_id()) {
                    Ok(request) => request,
                    Err(detail) => {
                        success(
                            id,
                            json!({"content":[{"type":"text","text":detail}],"isError":true}),
                        )?;
                        continue;
                    }
                };
                let mut entries = pending.lock().unwrap();
                if entries.contains_key(id) {
                    drop(entries);
                    error(id, -32600, "Duplicate active request id")?;
                    continue;
                }
                let cancelled = Arc::new(AtomicBool::new(false));
                entries.insert(id.clone(), cancelled.clone());
                if queue
                    .try_send(Job {
                        id: id.clone(),
                        request,
                        cancelled,
                    })
                    .is_err()
                {
                    entries.remove(id);
                    drop(entries);
                    error(id, -32000, "Request queue full")?;
                }
            }
            _ => error(id, -32601, "Method not found")?,
        }
    }
}

fn main() -> io::Result<()> {
    let exe = PathBuf::from(env::var_os("REMOTE_DEBUGGER_EXE").unwrap_or_default());
    if !exe.is_absolute() || !exe.is_file() {
        return Err(io::Error::other(
            "Set REMOTE_DEBUGGER_EXE to the installed RemoteDebugger.exe path",
        ));
    }
    let connection = env::var_os("REMOTE_DEBUGGER_CONNECTION")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let (queue, jobs) = mpsc::sync_channel::<Job>(8);
    let pending = Pending::default();
    let active = pending.clone();
    let worker = std::thread::spawn(move || {
        for job in jobs {
            let reply = client::call(&exe, connection.as_deref(), &job.request, &job.cancelled);
            if success(&job.id, tools::result(&job.request, reply)).is_err() {
                break;
            }
            // Keep the ID reserved until its previous reply has been flushed.
            active.lock().unwrap().remove(&job.id);
        }
    });
    let result = dispatch(io::stdin().lock(), queue, &pending);
    for cancelled in pending.lock().unwrap().values() {
        cancelled.store(true, Ordering::Release);
    }
    worker.join().expect("MCP dispatch thread failed");
    result
}
