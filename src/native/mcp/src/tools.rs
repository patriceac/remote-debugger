use serde_json::{Value, json};
use std::sync::LazyLock;

// Keep one source of truth for tools/list and the arguments accepted at dispatch.
static CATALOG: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("catalog.json")).unwrap());

fn schema(tool: &Value) -> Value {
    let mut input = json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object", "additionalProperties": false, "properties": {}
    });
    for (field, kind) in tool["properties"].as_object().unwrap() {
        input["properties"][field] = CATALOG["types"][kind.as_str().unwrap()].clone();
    }
    if let Some(required) = tool.get("required") {
        input["required"] = required.clone();
    }
    input
}

pub fn list() -> Value {
    CATALOG["tools"].as_array().unwrap().iter().map(|tool| {
        let read = tool["readOnly"].as_bool().unwrap();
        let op = &tool["operation"];
        json!({
            "name": tool["name"], "description": tool["description"], "inputSchema": schema(tool),
            "annotations": {
                "readOnlyHint": read, "destructiveHint": !read && op != "local.view",
                "idempotentHint": read, "openWorldHint": op != "local.status" && op != "local.view"
            },
            "execution": {"taskSupport": "forbidden"}
        })
    }).collect()
}

fn valid_uuid(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.len() != 36
        || !bytes.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
    {
        return false;
    }
    matches!(
        id,
        "00000000-0000-0000-0000-000000000000" | "ffffffff-ffff-ffff-ffff-ffffffffffff"
    ) || (matches!(bytes[14], b'1'..=b'8')
        && matches!(bytes[19].to_ascii_lowercase(), b'8' | b'9' | b'a' | b'b'))
}

fn identifier(text: &str, spec: &Value) -> bool {
    let lower = |s: &str| {
        s.len() == 32
            && s.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    };
    let upper = |s: &str| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_lowercase())
    };
    match spec["pattern"].as_str() {
        None => true,
        Some("^local-[a-f0-9]{32}$") => text.strip_prefix("local-").is_some_and(lower),
        Some("^[a-f0-9]{32}$") => lower(text),
        Some("^[A-F0-9]{64}$") => upper(text),
        Some(r"^[A-F0-9]{64}\.[A-F0-9]{64}$") => text
            .split_once('.')
            .is_some_and(|(a, b)| upper(a) && upper(b)),
        _ => spec["format"] == "uuid" && valid_uuid(text),
    }
}

fn validate(spec: &Value, value: &mut Value) -> Result<(), String> {
    match (spec["type"].as_str(), value) {
        (Some("object"), Value::Object(args)) => {
            let properties = spec["properties"].as_object().unwrap();
            if let Some(field) = args.keys().find(|k| !properties.contains_key(*k)) {
                return Err(format!("Unexpected argument {field}"));
            }
            for (field, rule) in properties {
                if let Some(input) = args.get_mut(field) {
                    validate(rule, input).map_err(|why| format!("{field}: {why}"))?;
                } else if let Some(default) = rule.get("default") {
                    args.insert(field.clone(), default.clone());
                } else if spec["required"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|k| k == field))
                {
                    return Err(format!("Missing argument {field}"));
                }
            }
        }
        (Some("array"), Value::Array(values)) => {
            if (values.len() as u64) < spec["minItems"].as_u64().unwrap_or(0)
                || values.len() as u64 > spec["maxItems"].as_u64().unwrap()
            {
                return Err("Invalid array length".into());
            }
            for item in values {
                validate(&spec["items"], item)?;
            }
        }
        (Some("integer"), Value::Number(number)) => {
            let n = number.as_f64().ok_or("Invalid number")?;
            if n.fract() != 0.0
                || n > spec["maximum"].as_f64().unwrap()
                || spec["minimum"].as_f64().is_some_and(|min| n < min)
                || spec["exclusiveMinimum"]
                    .as_f64()
                    .is_some_and(|min| n <= min)
            {
                return Err("Expected an integer within range".into());
            }
            *number = (n as i64).into();
        }
        (Some("string"), Value::String(s)) => {
            // The desktop and the previous SDK measure string bounds in UTF-16 code units.
            let len = s.encode_utf16().count() as u64;
            if s.contains('\0')
                || !identifier(s, spec)
                || len < spec["minLength"].as_u64().unwrap_or(0)
                || spec["maxLength"].as_u64().is_some_and(|max| len > max)
                || spec["enum"]
                    .as_array()
                    .is_some_and(|a| !a.iter().any(|k| k == s.as_str()))
            {
                return Err("Invalid string".into());
            }
        }
        _ => return Err(format!("Expected {}", spec["type"])),
    }
    Ok(())
}

pub fn request(name: &str, mut args: Value, generated_id: &str) -> Result<Value, String> {
    let tool = CATALOG["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == name)
        .ok_or("Unknown tool")?;
    validate(&schema(tool), &mut args)?;
    let fields = args.as_object_mut().unwrap();
    let id = fields
        .remove("requestId")
        .unwrap_or_else(|| Value::from(generated_id));
    let mut request = json!({
        "operation": tool["operation"], "id": id, "timeoutSeconds": fields.remove("timeoutSeconds")
    });
    if let Some(target) = fields.remove("targetId") {
        request["targetId"] = target;
    }
    if matches!(name, "remote_android_tap" | "remote_android_swipe") {
        let mut points = vec![json!([args["x"], args["y"]])];
        if name == "remote_android_swipe" {
            points.push(json!([args["endX"], args["endY"]]));
        }
        args = json!({"layoutId": args["layoutId"], "strokes": [
            {"start": 0, "duration": args["durationMs"], "points": points}
        ]});
    }
    request["args"] = args;
    Ok(request)
}

fn reject(reply: &mut Value, error: &str, message: &str) {
    reply["ok"] = false.into();
    reply["error"] = error.into();
    reply["message"] = message.into();
}

pub fn result(request: &Value, mut reply: Value) -> Value {
    let op = request["operation"].as_str().unwrap_or_default();
    let args = &request["args"];
    let target = reply["targetId"].as_str().unwrap_or_default();
    let matching = match op {
        "local.status" => identifier(target, &CATALOG["types"]["localTarget"]),
        "status" => identifier(target, &CATALOG["types"]["remoteTarget"]),
        "reports" => target == "local-reports",
        _ => request["targetId"] == target,
    };
    if reply["id"] != request["id"]
        || !reply["ok"].is_boolean()
        // A failure may omit the target before dispatch, but a reply for a
        // different session must never expose its machine, message or data.
        || !matching && (!reply["targetId"].is_null()
            || !reply["machine"].is_null()
            || !reply["data"].is_null())
        || (reply["ok"] == true
            && (reply["rpcOk"] != true
                || !matching
                || reply["machine"]
                    .as_str()
                    .is_none_or(|s| s.trim().is_empty())))
    {
        // Never put another request's device details or report data into
        // either the structured result or the text version of this error.
        reply = json!({"id":request["id"], "targetId":request["targetId"],
            "machine":null, "data":null, "rpcOk":null, "exitCode":null});
        reject(
            &mut reply,
            "invalid_reply",
            "The CLI result did not confirm the requested operation and target.",
        );
    }
    let frame = op == "local.viewer_frame";
    let input = matches!(op, "local.viewer_click" | "local.viewer_key");
    if (frame || input) && reply["ok"] == true {
        let data = &reply["data"];
        let valid_frame = if frame {
            identifier(
                data["frameId"].as_str().unwrap_or_default(),
                &CATALOG["types"]["frameId"],
            )
        } else {
            data["frameId"] == args["frameId"]
        };
        if data["sessionId"] != args["sessionId"] || !valid_frame {
            reject(
                &mut reply,
                "invalid_reply",
                "The viewer did not confirm the requested session and frame.",
            );
        }
    }
    if (frame || input) && reply["ok"] != true {
        reply["data"] = Value::Null;
    }
    if (input || op.starts_with("android."))
        && reply["ok"] == true
        && reply["data"]["applied"] != true
    {
        reject(
            &mut reply,
            "input_rejected",
            "Input was not confirmed. Check the screen before taking further action. Never retry automatically.",
        );
    }
    let mut content = Vec::new();
    if (op == "screenshot" || frame) && reply["ok"] == true {
        if reply["data"]["data"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
        {
            let mut image = json!({"type": "image", "mimeType": "image/jpeg"});
            image["data"] = reply["data"]
                .as_object_mut()
                .unwrap()
                .remove("data")
                .unwrap();
            content.push(image);
        } else {
            reject(
                &mut reply,
                "invalid_image",
                "The agent did not return screenshot data.",
            );
        }
    }
    content.insert(0, json!({"type":"text", "text": reply.to_string()}));
    let mut output = json!({"isError": reply["ok"] != true});
    output["content"] = content.into();
    output["structuredContent"] = reply;
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "39d70e7c-8789-4e56-9171-e51aba956920";
    fn remote() -> String {
        format!("{}.{}", "A".repeat(64), "B".repeat(64))
    }
    fn local() -> String {
        format!("local-{}", "a".repeat(32))
    }

    #[test]
    fn scope_defaults_and_arguments() {
        assert_eq!(list().as_array().unwrap().len(), 22);
        let args = json!({"deviceId":"D".repeat(64), "targetId":local()});
        let connect = request("local_connect", args.clone(), ID).unwrap();
        assert_eq!(connect["timeoutSeconds"], 90);
        assert_eq!(connect["args"], json!({"deviceId":"D".repeat(64)}));
        for field in ["targetId", "host"] {
            let mut invalid = args.clone();
            invalid[field] = remote().into();
            assert!(request("local_connect", invalid, ID).is_err());
        }
        assert!(request("remote_system", json!({"targetId":local()}), ID).is_err());
        let screenshot = request("remote_screenshot", json!({"targetId":remote()}), ID).unwrap();
        assert_eq!(
            screenshot["args"],
            json!({"monitor":0,"maxWidth":1920,"quality":80})
        );
        assert!(request("remote_run", json!({}), ID).is_err());
        let mut args = json!({"targetId":remote(),"path":"é🎨","requestId":ID});
        let info = request("remote_file_info", args.clone(), "different").unwrap();
        assert_eq!(info["id"], ID);
        assert_eq!(info["args"]["path"], args["path"]);
        args["path"] = json!("a\0b");
        assert!(request("remote_file_info", args, ID).is_err());
    }

    #[test]
    fn diagnostics_require_a_windows_pid_and_never_expose_crossed_replies() {
        let mut args = json!({"targetId":remote(),"pid":2147483647});
        let req = request("remote_process_info", args.clone(), ID).unwrap();
        args["pid"] = json!(2147483648u64);
        assert!(request("remote_process_info", args, ID).is_err());
        let mut reply = json!({"id":ID,"ok":true,"rpcOk":true,"targetId":remote(),
            "machine":"fixture","data":{"private":"other session"}});
        assert_eq!(result(&req, reply.clone())["isError"], false);
        for (field, invalid) in [
            ("targetId", local()),
            ("machine", "  ".to_owned()),
            ("id", "another".to_owned()),
        ] {
            let previous = reply[field].take();
            reply[field] = invalid.into();
            let error = result(&req, reply.clone());
            assert_eq!(error["structuredContent"]["error"], "invalid_reply");
            assert_eq!(error["structuredContent"]["targetId"], remote());
            assert!(!error.to_string().contains("other session"));
            reply[field] = previous;
        }
        reply["ok"] = false.into();
        reply["targetId"] = json!(format!("{}.{}", "A".repeat(64), "C".repeat(64)));
        reply["message"] = "other session".into();
        let crossed = result(&req, reply);
        assert_eq!(crossed["structuredContent"]["error"], "invalid_reply");
        assert!(!crossed.to_string().contains("other session"));
        let offline = result(&req, json!({"id":ID,"ok":false,"error":"not_connected"}));
        assert_eq!(offline["structuredContent"]["error"], "not_connected");
    }

    #[test]
    fn viewer_images_only_leave_on_confirmed_sessions() {
        let args = json!({"sessionId":"C".repeat(64), "targetId":local()});
        let req = request("local_viewer_frame", args, ID).unwrap();
        let mut reply = json!({"id":ID,"ok":true,"rpcOk":true,"machine":"test","targetId":local(),
            "data":{"sessionId":"C".repeat(64),"frameId":"a".repeat(32),"data":"/9j/2Q=="}});
        let frame = result(&req, reply.clone());
        assert_eq!(frame["content"][1]["data"], "/9j/2Q==");
        assert!(!frame["structuredContent"].to_string().contains("/9j/2Q=="));
        reply["data"]["sessionId"] = json!("D".repeat(64));
        let failed = result(&req, reply);
        assert_eq!(failed["isError"], true);
        assert!(!failed.to_string().contains("/9j/2Q=="));
    }

    #[test]
    fn android_mappings_validate_nested_points_and_require_confirmation() {
        let args = json!({"targetId":remote(),"layoutId":ID,"x":1,"y":2,"endX":0,"endY":3});
        let req = request("remote_android_swipe", args, ID).unwrap();
        assert_eq!(req["operation"], "android.touch");
        assert_eq!(
            req["args"]["strokes"],
            json!([{"points":[[1,2],[0,3]],"start":0,"duration":300}])
        );
        let mut gesture =
            json!({"targetId":remote(),"layoutId":ID,"strokes":[{"duration":10,"points":[[0,0]]}]});
        assert_eq!(
            request("remote_android_gesture", gesture.clone(), ID).unwrap()["args"]["strokes"][0]["start"],
            0
        );
        gesture["strokes"][0]["points"][0][1] = json!(-1);
        assert!(request("remote_android_gesture", gesture, ID).is_err());
        let reply =
            json!({"id":ID,"ok":true,"rpcOk":true,"targetId":remote(),"machine":"test","data":{}});
        assert_eq!(
            result(&req, reply)["structuredContent"]["error"],
            "input_rejected"
        );
    }
}
