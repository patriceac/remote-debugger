#[path = "../../controller/src/viewing.rs"]
mod viewing;

fn route(id: i32) -> &'static str {
    match id {
        1 => "Direct LAN",
        2 => "Direct WAN",
        3 => "Relay",
        _ => "",
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_viewer_ack(android: i32, path: i32, kind: u8) -> i32 {
    viewing::ack_before_decode(android == 0, route(path), kind) as i32
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_viewer_request(
    path: i32,
    flags: i32,
    fps: i32,
    monitor: i32,
    seconds: i32,
    result: &mut [i32; 2],
    output: &mut [u8; 512],
) -> i32 {
    let plan = viewing::Options {
        android: flags & 1 != 0,
        follow: flags & 2 != 0,
        pause: flags & 4 != 0,
        economy: flags & 8 != 0,
        h264: flags & 16 != 0,
        fps: fps.max(1) as u32,
        monitor,
        seconds: seconds.max(1) as u32,
    }
    .negotiate(route(path));
    let mut dst = &mut output[..];
    if serde_json::to_writer(&mut dst, &plan.args).is_err() {
        return -1;
    }
    result[0] = plan.seconds as i32;
    result[1] = plan.windows as i32 | (plan.follow as i32) << 1 | (plan.interactive as i32) << 2;
    512 - dst.len() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_receives_only_the_negotiated_json_bytes() {
        let mut metadata = [0; 2];
        let mut buf = [0xff; 512];
        let n = rd_viewer_request(3, 30, 30, -1, 43200, &mut metadata, &mut buf);
        assert_eq!(metadata, [43200, 3]);
        let args: serde_json::Value = serde_json::from_slice(&buf[..n as usize]).unwrap();
        assert_eq!(args["monitor"], -1);
        assert_eq!(args["fps"], 3);
        assert_eq!(args["h264"], true);
        assert_eq!(rd_viewer_ack(1, 2, 1), 0);
        assert_eq!(rd_viewer_ack(1, 2, 2), 1);
    }
}
