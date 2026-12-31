//! CLI statistics count presented JPEG frames, including a delayed presenter.
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;

#[derive(Deserialize)]
struct Sample {
    sequence: i64,
    arrival: f64,
    capture: f64,
    copy: f64,
    jpeg: f64,
    length: u32,
    hash: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Run {
    samples: Vec<Sample>,
    seconds: f64,
    cpu: f64,
    cores: u32,
    fps: u32,
    delay: u32,
    geometry: Value,
    encoded_width: u32,
    encoded_height: u32,
}

fn report(input: &[u8]) -> Option<Value> {
    let run: Run = serde_json::from_slice(input).ok()?;
    let samples = &run.samples;
    let last = samples.last()?;
    if run.seconds <= 0.0 || run.cores == 0 {
        return None;
    }
    let count = samples.len() as f64;
    let mean = |field: fn(&Sample) -> f64| samples.iter().map(field).sum::<f64>() / count;
    let sequences: Vec<_> = samples.iter().map(|s| s.sequence).collect();
    let hashes: HashSet<_> = samples.iter().map(|s| &s.hash).collect();
    // The existing CLI estimates the wire size from Base64 length plus envelope.
    let bytes: u64 = samples.iter().map(|s| u64::from(s.length) + 400).sum();
    let mut gaps: Vec<_> = samples
        .windows(2)
        .map(|p| p[1].arrival - p[0].arrival)
        .collect();
    gaps.sort_unstable_by(f64::total_cmp);
    let p95 = if gaps.is_empty() {
        0.0
    } else {
        gaps[(gaps.len() - 1) * 95 / 100]
    };
    Some(json!({
        "ok":true, "transport":"TLS framed JPEG, receipt ACK, newest pending frame only",
        "requestedFps":run.fps, "frames":samples.len(), "presentationDelayMs":run.delay,
        "presentedSequences":sequences, "framesSkipped":last.sequence.checked_sub(samples.len() as i64 - 1)?,
        "distinctFrames":hashes.len(), "durationSeconds":run.seconds, "receivedFps":count / run.seconds,
        "estimatedApplicationMbitPerSecond":bytes as f64 * 8.0 / run.seconds / 1e6,
        "meanCaptureEncodeMs":mean(|s| s.capture), "meanCopyMs":mean(|s| s.copy), "meanJpegMs":mean(|s| s.jpeg),
        "interFrameP95Ms":p95, "controllerCpuPercentTotalMachine":run.cpu / run.seconds / f64::from(run.cores) * 100.0,
        "geometry":run.geometry, "encodedWidth":run.encoded_width, "encodedHeight":run.encoded_height,
        "decodeAndDisplayMeasured":false
    }))
}

/// # Safety
/// The caller lends disjoint readable input and writable output for this call.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_cli_stream_report(
    input: *const u8,
    len: usize,
    output: *mut u8,
    capacity: usize,
) -> i32 {
    if input.is_null() || output.is_null() || !(1..=16 * 1024 * 1024).contains(&len) {
        return -1;
    }
    let Some(value) = report(unsafe { std::slice::from_raw_parts(input, len) }) else {
        return -1;
    };
    let bytes = value.to_string();
    if bytes.len() > capacity {
        return -1;
    }
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), output, bytes.len()) };
    bytes.len() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_duplicates_and_gaps_are_measured_on_presentation() {
        let frame = |sequence, arrival, hash: &str| {
            json!({
                "sequence":sequence, "arrival":arrival, "capture":5, "copy":1, "jpeg":4, "length":600, "hash":hash
            })
        };
        let input = json!({
            "samples":[frame(0, 10, "a"), frame(3, 70, "b"), frame(4, 90, "b")],
            "fps":30, "delay":10, "seconds":2, "cpu":1, "cores":4,
            "geometry":{"x":-10}, "encodedWidth":10, "encodedHeight":5
        });
        let result = report(input.to_string().as_bytes()).unwrap();
        assert_eq!(result["presentedSequences"], json!([0, 3, 4]));
        assert_eq!(result["framesSkipped"], 2);
        assert_eq!(result["distinctFrames"], 2);
        assert_eq!(result["interFrameP95Ms"], 20.0);
        assert_eq!(result["estimatedApplicationMbitPerSecond"], 0.012);
        assert_eq!(result["controllerCpuPercentTotalMachine"], 12.5);
    }
}
