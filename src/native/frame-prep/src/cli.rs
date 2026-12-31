//! Resolve each CLI command once, including local platform operations.
use crate::{catalog_sources, cli_platform, cli_remote};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{io, path::PathBuf};

#[derive(Deserialize)]
pub(super) struct Request {
    pub args: Vec<String>,
    pub root: PathBuf,
    pub installed: bool,
}

type Response = (i32, String);

pub(super) fn run(request: Request, cancelled: &dyn Fn() -> bool, interactive: bool) -> Response {
    let default_root = request.root.clone();
    dispatch(request, cancelled, &|job| {
        let remote = matches!(
            job["operation"].as_str(),
            Some(
                "Connected"
                    | "Worker"
                    | "Sync"
                    | "Screenshot"
                    | "Stream"
                    | "Upload"
                    | "Download"
                    | "Call"
            )
        );
        if remote {
            cli_remote::run(job, cancelled, &default_root, interactive)
        } else {
            cli_platform::run(job, cancelled, &default_root)
        }
    })
}

fn failure(e: io::Error) -> (i32, String) {
    let remote = rd_controller::remote_error_code(&e);
    let code = remote.unwrap_or(match e.kind() {
        io::ErrorKind::Interrupted => "cancelled",
        io::ErrorKind::PermissionDenied => "access_denied",
        io::ErrorKind::Unsupported => "unsupported",
        _ => "transport_or_input",
    });
    (
        if remote.is_some() || e.kind() == io::ErrorKind::Unsupported {
            1
        } else {
            2
        },
        format!(
            "{}\r\n",
            json!({"ok":false,"error":code,"message":e.to_string()})
        ),
    )
}

fn dispatch(
    request: Request,
    cancelled: &dyn Fn() -> bool,
    execute: &dyn Fn(&Value) -> io::Result<Response>,
) -> Response {
    let Request { args, root, .. } = request;
    if !root.is_absolute() || args.first().is_none_or(|a| a != "cli") {
        return failure(io::ErrorKind::InvalidInput.into());
    }
    if cancelled() {
        return failure(io::ErrorKind::Interrupted.into());
    }
    let verb = args.get(1).map_or("help", String::as_str);
    let tail = args.get(2..).unwrap_or_default();
    let (loopback, scope) = match rd_local_api::workspace_scope(tail) {
        Ok(scope) => scope,
        Err(e) => return failure(e),
    };
    let has = |key| tail.iter().any(|a| a == key);
    let option = |key: &str| tail.windows(2).find(|p| p[0] == key).map(|p| &p[1]);
    let invalid = |message| failure(io::Error::new(io::ErrorKind::InvalidInput, message));
    if loopback && (verb != "connected" || has("--connection")) {
        return invalid("Use --loopback-only with an isolated local connected request.");
    }
    for (i, flag) in tail.iter().enumerate() {
        if flag.to_ascii_lowercase().starts_with("--connection")
            && (flag != "--connection"
                || !matches!(
                    verb,
                    "pair"
                        | "connected"
                        | "call"
                        | "sync"
                        | "screenshot"
                        | "stream"
                        | "upload"
                        | "download"
                )
                || tail
                    .get(i + 1)
                    .is_none_or(|s| s.trim().is_empty() || s.trim_start().starts_with("--")))
        {
            return invalid("Use --connection FILE with a saved-session command.");
        }
    }
    if let Some(result) = catalog_sources::cli(&args, &root, cancelled) {
        if cancelled() {
            return failure(io::ErrorKind::Interrupted.into());
        }
        return result.map_or_else(failure, |value| (0, format!("{value}\r\n")));
    }

    let scoped = matches!(
        verb,
        "admin-status" | "device-id" | "updater-status" | "discover" | "auto-wan"
    );
    if scope.is_some()
        && !scoped
        && !matches!(
            verb,
            "pair"
                | "wake"
                | "connected"
                | "approve-device"
                | "network-profile"
                | "internet-import"
                | "admin-import"
                | "admin-disable"
        )
    {
        return invalid("This command does not accept --data-root.");
    }
    let profile = match scope.filter(|_| scoped) {
        Some(path) => match std::path::absolute(path) {
            Ok(path) => path,
            Err(e) => return failure(e),
        },
        None => root.clone(),
    };
    if matches!(
        verb,
        "platform-status" | "platform-provision" | "maintenance-check-local"
    ) && !tail.is_empty()
    {
        return invalid("This command does not accept additional arguments.");
    }
    if scoped
        && verb != "auto-wan"
        && tail.len()
            != 2 * usize::from(scope.is_some()) + usize::from(verb == "device-id" && has("--new"))
    {
        return invalid("Unexpected local profile argument.");
    }
    let native = match verb {
        "admin-status" | "updater-status" | "discover" => {
            vec!["cli".into(), verb.into()]
        }
        "device-id" if !has("--new") => vec!["cli".into(), verb.into()],
        "auto-wan" => {
            if !matches!(tail, [_] | [_, _, _]) || tail.len() == 3 && tail[1] != "--data-root" {
                return invalid("Use auto-wan on, off or status on the receiving PC.");
            }
            vec!["cli".into(), verb.into(), tail[0].clone()]
        }
        _ => args.clone(),
    };
    // Diagnostic calls use the host cancellation token.
    if verb != "call"
        && let Some(result) = rd_desktop_cli::execute(&native, &profile)
    {
        return result;
    }

    // Resolve the CLI operation once before reading any redirected input.
    let operation = match verb {
        "maintenance-check-local" => "CheckLocal",
        "device-id" if has("--new") => "Reactivate",
        "approve-device" => "Approve",
        "admin-import" => "AdminImport",
        "admin-disable" => "AdminDisable",
        "network-profile" => "NetworkProfile",
        "internet-import" => "InternetImport",
        "platform-status" => "PlatformStatus",
        "platform-provision" => "Provision",
        "discover" => "LanDiscovery",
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
            "loopback":loopback, "monitorInput":has("--cancel-on-stdin-close")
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
            "Call" => {
                job["nativeCall"] = json!(rd_desktop_cli::diagnostic_path(&args).is_some());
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
    job.and_then(|job| execute(&job)).unwrap_or_else(failure)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn commands_preserve_first_option_scope_and_input_ownership() {
        let run = |line: &str| {
            dispatch(
                Request {
                    args: line.split_whitespace().map(str::to_owned).collect(),
                    root: std::env::temp_dir().join("rd-cli-missing-profile"),
                    installed: false,
                },
                &|| false,
                &|job| Ok((0, job.to_string())),
            )
        };
        let (code, output) = run(
            "cli connected --request - --connection first --connection second --cancel-on-stdin-close",
        );
        assert_eq!(code, 0);
        let job: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(job["operation"], "Connected");
        assert_eq!(job["connection"], "first");
        assert_eq!(job["monitorInput"], true);
        for (command, native) in [
            ("cli call --request -", true),
            ("cli call --request - --connection saved", false),
            ("cli call --request --invalid", false),
        ] {
            let (code, data) = run(command);
            assert_eq!(code, 0);
            assert_eq!(
                serde_json::from_str::<Value>(&data).unwrap()["nativeCall"],
                native
            );
        }
        let (_, stream) =
            run("cli stream --fps 90 --seconds -1 --present-delay-ms 6000 --monitor -1");
        let stream: Value = serde_json::from_str(&stream).unwrap();
        assert_eq!(stream["fps"], 30);
        assert_eq!(stream["seconds"], 1);
        assert_eq!(stream["delay"], 5000);
        assert_eq!(stream["monitor"], -1);
        assert_eq!(run("cli stream --fps oops").0, 2);
        assert_eq!(run("cli help").0, 0);
        assert_eq!(run("cli").1, run("cli help").1);
        let (_, lan) = run("cli discover");
        assert_eq!(
            serde_json::from_str::<Value>(&lan).unwrap()["operation"],
            "LanDiscovery"
        );
        assert_eq!(run("cli invalid").0, 2);
        for line in [
            "cli auto-wan off --data-root",
            "cli auto-wan off --worker",
            "cli auto-wan on --connection other",
            "cli help --unattended-agent",
            "cli updater-status --check",
            "cli admin-status --worker",
            "cli platform-provision --status",
            "cli admin-disable --data-root --file",
            "cli admin-disable --data-root one --data-root two",
            "cli discover --loopback-only --data-root isolated",
            "cli call --request - --connection",
            "cli call --request - --Connection other",
            "cli call --request - --data-root other",
            "cli connected --request - --loopback-only",
        ] {
            assert_eq!(run(line).0, 2, "{line}");
        }
        let (code, reply) = failure(rd_controller::wire::remote_error(
            &json!({"error":"binary_mismatch"}),
        ));
        assert_eq!(code, 1);
        assert_eq!(
            serde_json::from_str::<Value>(&reply).unwrap()["error"],
            "binary_mismatch"
        );
    }
}
