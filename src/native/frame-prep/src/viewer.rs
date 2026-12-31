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

// WinForms uses fractional letterbox margins for both remote input and
// file drops. Coordinates outside the image must not select a remote pixel.
#[unsafe(no_mangle)]
pub extern "system" fn rd_viewer_point(
    left: i32,
    top: i32,
    width: i32,
    height: i32,
    vw: f64,
    vh: f64,
    x: f64,
    y: f64,
    rx: &mut i32,
    ry: &mut i32,
) -> i32 {
    if width <= 0 || height <= 0 || vw <= 0.0 || vh <= 0.0 {
        return 0;
    }
    let (w, h) = (f64::from(width), f64::from(height));
    let scale = (vw / w).min(vh / h);
    let x = (x - (vw - w * scale) / 2.0) / scale;
    let y = (y - (vh - h * scale) / 2.0) / scale;
    if !(0.0..w).contains(&x) || !(0.0..h).contains(&y) {
        return 0;
    }
    let (Some(x), Some(y)) = (left.checked_add(x as i32), top.checked_add(y as i32)) else {
        return 0;
    };
    (*rx, *ry) = (x, y);
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_viewer_cursor(
    left: i32,
    top: i32,
    width: i32,
    height: i32,
    vw: i32,
    vh: i32,
    x: i32,
    y: i32,
    sx: &mut f32,
    sy: &mut f32,
) -> i32 {
    let (Some(x), Some(y)) = (x.checked_sub(left), y.checked_sub(top)) else {
        return 0;
    };
    if !(0..width).contains(&x) || !(0..height).contains(&y) || vw <= 0 || vh <= 0 {
        return 0;
    }
    let (vw, vh, w, h) = (vw as f32, vh as f32, width as f32, height as f32);
    let scale = (vw / w).min(vh / h);
    *sx = (vw - w * scale) / 2.0 + x as f32 * scale;
    *sy = (vh - h * scale) / 2.0 + y as f32 * scale;
    1
}

#[derive(Default)]
#[repr(C)]
pub struct MouseMove {
    time: i64,
    x: i32,
    y: i32,
    valid: i32,
}

#[unsafe(no_mangle)]
pub extern "system" fn rd_viewer_move(state: &mut MouseMove, x: i32, y: i32, now: i64) -> i32 {
    if state.valid != 0 && ((state.x, state.y) == (x, y) || now.saturating_sub(state.time) < 33) {
        return 0;
    }
    *state = MouseMove {
        time: now,
        x,
        y,
        valid: 1,
    };
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewer_maps_negative_origins_and_drops_margins_and_duplicate_moves() {
        let (mut x, mut y) = (0, 0);
        assert_eq!(
            rd_viewer_point(-1920, 0, 1920, 1080, 800., 600., 400., 74., &mut x, &mut y),
            0
        );
        assert_eq!(
            rd_viewer_point(-1920, 0, 1920, 1080, 800., 600., 400., 300., &mut x, &mut y),
            1
        );
        assert_eq!((x, y), (-960, 540));
        let (mut sx, mut sy) = (0., 0.);
        assert_eq!(
            rd_viewer_cursor(-1920, 0, 1920, 1080, 800, 600, x, y, &mut sx, &mut sy),
            1
        );
        assert_eq!((sx, sy), (400., 300.));
        let mut state = MouseMove::default();
        assert_eq!(rd_viewer_move(&mut state, 1, 1, 0), 1);
        assert_eq!(rd_viewer_move(&mut state, 2, 2, 32), 0);
        assert_eq!(rd_viewer_move(&mut state, 2, 2, 33), 1);
        assert_eq!(rd_viewer_move(&mut state, 2, 2, 66), 0);
    }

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
