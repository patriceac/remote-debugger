//! CLI statistics count presented JPEG frames, including a delayed presenter.
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    io, thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::FILETIME,
    System::Threading::{GetCurrentProcess, GetProcessTimes},
};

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

fn cpu_ticks() -> io::Result<u64> {
    let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut start,
            &mut end,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    Ok(ticks(kernel) + ticks(user))
}

pub(super) fn collect(
    job: &Value,
    invoke: &dyn Fn(&Value) -> io::Result<Value>,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<Value> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid stream frame.");
    let number = |v: &Value| {
        v.as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(invalid)
    };
    let delay = number(&job["delay"])?;
    let fps = number(&job["fps"])?;
    let start = Instant::now();
    let end = start + Duration::from_secs(u64::from(number(&job["seconds"])?));
    let cpu = cpu_ticks()?;
    let mut samples = Vec::new();
    let mut last = None;
    while Instant::now() < end && !cancelled() {
        let frame = invoke(&json!({"action":"nextFrame"}))?;
        if frame.is_null() {
            break;
        }
        let arrival = start.elapsed().as_secs_f64() * 1000.;
        let data = frame["data"].as_str().ok_or_else(invalid)?;
        samples.push(Sample {
            sequence: frame["sequence"].as_i64().ok_or_else(invalid)?,
            arrival,
            capture: frame["captureEncodeMs"].as_f64().ok_or_else(invalid)?,
            copy: frame["copyMs"].as_f64().unwrap_or_default(),
            jpeg: frame["jpegMs"].as_f64().unwrap_or_default(),
            length: u32::try_from(data.len()).map_err(|_| invalid())?,
            hash: format!("{:X}", Sha256::digest(data.as_bytes())),
        });
        last = Some(frame);
        let resume = (Instant::now() + Duration::from_millis(u64::from(delay))).min(end);
        while let Some(left) = resume.checked_duration_since(Instant::now()) {
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            thread::sleep(left.min(Duration::from_millis(25)));
        }
    }
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let frame = last.ok_or_else(|| io::Error::other("No stream frame received."))?;
    if let Some(path) = job["lastFrame"].as_str().filter(|s| !s.is_empty()) {
        rd_desktop_cli::save_screenshot(&frame, path, start)?;
    }
    let run = Run {
        samples,
        seconds: start.elapsed().as_secs_f64(),
        cpu: cpu_ticks()?.saturating_sub(cpu) as f64 / 1e7,
        cores: thread::available_parallelism().map_or(1, |n| n.get() as u32),
        fps,
        delay,
        geometry: frame["geometry"].clone(),
        encoded_width: number(&frame["encodedWidth"])?,
        encoded_height: number(&frame["encodedHeight"])?,
    };
    report(run).ok_or_else(invalid)
}

fn report(run: Run) -> Option<Value> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_stops_on_stream_end_or_cancellation() {
        let job = json!({"fps":30,"seconds":5,"delay":0});
        let i = std::cell::Cell::new(0);
        let next = |request: &Value| {
            assert_eq!(request["action"], "nextFrame");
            let sequence = i.get();
            i.set(sequence + 1);
            if sequence > 1 {
                return Ok(Value::Null);
            }
            Ok(
                json!({"sequence":sequence, "data":"frame", "captureEncodeMs":1,
                      "encodedWidth":20, "encodedHeight":10, "geometry":{}}),
            )
        };
        let report = collect(&job, &next, &|| false).unwrap();
        assert_eq!(report["presentedSequences"], json!([0, 1]));
        assert_eq!(report["distinctFrames"], 1);
        assert_eq!(
            collect(&job, &next, &|| true).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(i.get(), 3);
    }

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
        let result = report(serde_json::from_value(input).unwrap()).unwrap();
        assert_eq!(result["presentedSequences"], json!([0, 3, 4]));
        assert_eq!(result["framesSkipped"], 2);
        assert_eq!(result["distinctFrames"], 2);
        assert_eq!(result["interFrameP95Ms"], 20.0);
        assert_eq!(result["estimatedApplicationMbitPerSecond"], 0.012);
        assert_eq!(result["controllerCpuPercentTotalMachine"], 12.5);
    }
}
