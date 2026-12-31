//! Installed CLI entry point. Resolve a command once, before reading stdin.
//! Only operations bound to a managed transport, store or registered Windows
//! service return a typed request to the host.
use crate::catalog_sources;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{io, path::PathBuf};

#[derive(Deserialize)]
struct Request {
    args: Vec<String>,
    root: PathBuf,
    installed: bool,
}

const HOST: i32 = 3;

fn failure(e: io::Error) -> (i32, String) {
    let code = match e.kind() {
        io::ErrorKind::Interrupted => "cancelled",
        io::ErrorKind::PermissionDenied => "access_denied",
        _ => "transport_or_input",
    };
    (
        2,
        format!(
            "{}\r\n",
            json!({"ok":false,"error":code,"message":e.to_string()})
        ),
    )
}

fn dispatch(request: Request, cancelled: &dyn Fn() -> bool) -> (i32, String) {
    let Request {
        args,
        root,
        installed,
    } = request;
    if !root.is_absolute() || args.first().is_none_or(|a| a != "cli") {
        return failure(io::ErrorKind::InvalidInput.into());
    }
    if cancelled() {
        return failure(io::ErrorKind::Interrupted.into());
    }
    if let Some(result) = catalog_sources::cli(&args, &root, cancelled) {
        if cancelled() {
            return failure(io::ErrorKind::Interrupted.into());
        }
        return result.map_or_else(failure, |value| (0, format!("{value}\r\n")));
    }

    let verb = args.get(1).map_or("help", String::as_str);
    let tail = args.get(2..).unwrap_or_default();
    let has = |key| tail.iter().any(|a| a == key);
    let option = |key: &str| tail.windows(2).find(|p| p[0] == key).map(|p| &p[1]);
    let scoped = matches!(
        verb,
        "admin-status" | "device-id" | "updater-status" | "discover" | "auto-wan"
    );
    let profile = match option("--data-root").filter(|_| scoped) {
        Some(path) => match std::path::absolute(path) {
            Ok(path) => path,
            Err(e) => return failure(e),
        },
        None => root.clone(),
    };
    // LAN-only discovery uses the host's LAN implementation. Never fall back
    // to it when the private profile exists but cannot be opened.
    let lan =
        verb == "discover" && matches!(profile.join("internet.dpapi").try_exists(), Ok(false));
    let native = match verb {
        "help" | "check-video" | "admin-status" | "updater-status" => {
            vec!["cli".into(), verb.into()]
        }
        "device-id" if !has("--new") => vec!["cli".into(), verb.into()],
        "discover" if !lan => vec!["cli".into(), verb.into()],
        "auto-wan" => {
            let mut command = vec!["cli".into(), verb.into()];
            if let Some(mode) = tail.first() {
                if !matches!(mode.as_str(), "status" | "on" | "off") {
                    return failure(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Use auto-wan on, off or status on the receiving PC.",
                    ));
                }
                command.push(mode.clone());
            }
            command
        }
        _ => args.clone(),
    };
    // A native diagnostic call can leave a cancelled stdin reader alive until
    // process exit. Only the installed host keeps the module loaded that long.
    if !lan
        && (installed || verb != "call")
        && let Some(result) = rd_desktop_cli::execute(&native, &profile)
    {
        return result;
    }

    // These are platform operations, not a second CLI invocation. Keep
    // explicit connection files and workers with their original owners.
    let operation = match verb {
        "maintenance-check-local" => "CheckLocal",
        "device-id" if has("--new") => "Reactivate",
        "approve-device" => "Approve",
        "wake" => "Wake",
        "admin-import" => "AdminImport",
        "admin-disable" => "AdminDisable",
        "network-profile" => "NetworkProfile",
        "internet-import" => "InternetImport",
        "platform-status" => "PlatformStatus",
        "platform-provision" => "Provision",
        "discover" if lan => "LanDiscovery",
        "pair" => "Pair",
        "connected" if has("--worker") => "Worker",
        "connected" => "Connected",
        "sync" => "Sync",
        "screenshot" => "Screenshot",
        "stream" => "Stream",
        "upload" => "Upload",
        "download" => "Download",
        "call" => "Call",
        _ => {
            return failure(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Unknown CLI verb.",
            ));
        }
    };
    let number = |key: &str, default: i32| {
        option(key).map_or(Ok(default), |v| {
            v.trim().parse::<i32>().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("Expected an integer for {key}."),
                )
            })
        })
    };
    let value = |key| option(key).map_or("", String::as_str);
    let job = (|| -> io::Result<Value> {
        let mut job = json!({
            "operation":operation, "root":option("--data-root"), "connection":option("--connection"),
            "file":value("--file"), "path":value("--path"), "request":value("--request"),
            "loopback":has("--loopback-only"), "monitorInput":has("--cancel-on-stdin-close")
        });
        match operation {
            "Pair" | "Approve" => {
                job["fingerprint"] = json!(value("--fingerprint"));
                job["name"] = json!(value("--name"));
                if operation == "Pair" {
                    job["host"] = json!(value("--host"));
                    job["supportId"] = json!(option("--support-id"));
                    job["port"] = json!(number("--port", 45832)?);
                }
            }
            "Wake" => {
                job["mac"] = json!(value("--mac"));
                job["address"] = json!(value("--address"));
                job["port"] = json!(number("--port", 9)?);
            }
            "Screenshot" | "Stream" => {
                job["monitor"] = json!(number("--monitor", 0)?);
                if operation == "Stream" {
                    job["seconds"] = json!(number("--seconds", 10)?.clamp(1, 290));
                    job["fps"] = json!(number("--fps", 30)?.clamp(1, 30));
                    job["delay"] = json!(number("--present-delay-ms", 0)?.clamp(0, 5000));
                    job["lastFrame"] = json!(value("--last-frame"));
                    job["report"] = json!(value("--report"));
                }
            }
            _ => {}
        }
        Ok(job)
    })();
    job.map_or_else(failure, |value| (HOST, value.to_string()))
}

type Cancel = extern "system" fn() -> i32;
type Emit = extern "system" fn(*const u8, usize) -> i32;

/// # Safety
/// The caller lends a readable JSON request and both callbacks until return.
/// Emit copies the UTF-8 bytes synchronously. A failed write is never retried.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_cli_dispatch(
    input: *const u8,
    len: usize,
    cancel: Option<Cancel>,
    emit: Option<Emit>,
) -> i32 {
    let (Some(cancel), Some(emit)) = (cancel, emit) else {
        return -1;
    };
    if input.is_null() || !(1..=512 * 1024).contains(&len) {
        return -1;
    }
    let Ok(request) = serde_json::from_slice(unsafe { std::slice::from_raw_parts(input, len) })
    else {
        return -1;
    };
    let (code, text) = dispatch(request, &|| cancel() != 0);
    if emit(text.as_ptr(), text.len()) == 1 {
        code
    } else {
        -1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_jobs_preserve_first_option_scope_and_input_ownership() {
        let run = |line: &str| {
            dispatch(
                Request {
                    args: line.split_whitespace().map(str::to_owned).collect(),
                    root: std::env::temp_dir().join("rd-cli-missing-profile"),
                    installed: false,
                },
                &|| false,
            )
        };
        let (code, output) = run(
            "cli connected --request - --connection first --connection second --cancel-on-stdin-close",
        );
        assert_eq!(code, HOST);
        let job: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(job["operation"], "Connected");
        assert_eq!(job["connection"], "first");
        assert_eq!(job["monitorInput"], true);
        assert_eq!(run("cli call --request -").0, HOST);
        let (_, stream) =
            run("cli stream --fps 90 --seconds -1 --present-delay-ms 6000 --monitor -1");
        let stream: Value = serde_json::from_str(&stream).unwrap();
        assert_eq!(stream["fps"], 30);
        assert_eq!(stream["seconds"], 1);
        assert_eq!(stream["delay"], 5000);
        assert_eq!(stream["monitor"], -1);
        assert_eq!(run("cli stream --fps oops").0, 2);
        assert_eq!(run("cli help").0, 0);
        assert_eq!(run("cli invalid").0, 2);
    }
}
