//! Same 36-point history and physical-pixel layout as ResourceMiniCharts.
use crate::{draw::*, model::View};
use serde_json::Value;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use windows_sys::Win32::Graphics::Gdi::{COLOR_GRAYTEXT, DT_END_ELLIPSIS, DT_SINGLELINE, GetSysColor};

const HISTORY: usize = 36;
type Sample = [Option<f64>; 4];
#[derive(Default)]
pub struct Charts {
    history: VecDeque<Sample>,
    measured: Option<Instant>,
}
fn sample(system: &Value) -> Sample {
    let number = |k: &str| system[k].as_f64().filter(|v| v.is_finite());
    let memory = number("physicalMemoryTotalBytes")
        .zip(number("physicalMemoryAvailableBytes"))
        .filter(|(t, a)| *t > 0. && *a >= 0.)
        .map(|(t, a)| ((t - a) / t * 100.).clamp(0., 100.));
    [number("cpuPercentTotalMachine"), memory, number("diskBusyPercent"), number("gpuPercent")]
}
fn formatted(value: Option<f64>) -> String {
    value.map_or_else(|| "—".into(), |v| format!("{:.0}%", v.round()))
}
impl Charts {
    pub fn accept(&mut self, system: &Value) {
        if self.history.len() == HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(sample(system));
        self.measured = Some(Instant::now());
    }
    pub fn stale(&mut self) {
        self.measured = None;
    }
    pub fn is_stale(&self) -> bool {
        self.measured.is_none_or(|t| t.elapsed() > Duration::from_secs(15))
    }
    fn values(&self) -> Sample {
        if self.is_stale() {
            return [None; 4];
        }
        self.history.back().copied().unwrap_or_default()
    }
    pub fn accessible_label(&self, view: &View) -> String {
        if self.is_stale() {
            return view.text("ResourcesUnavailable").into();
        }
        let [cpu, memory, disk, gpu] = self.values().map(formatted);
        format!("CPU {cpu}, RAM {memory}, {} {disk}, GPU {gpu}", view.text("DiskActivity"))
    }
    // WinForms uses physical rectangle widths for column division and scales
    // pen widths separately. Rounding the graph to logical pixels first drifts
    // the labels at 125% DPI and clips the last sample at fractional widths.
    pub fn draw_pixels(&self, c: &Canvas, b: Rect, view: &View) {
        let Rect(x, y, w, h) = b;
        if w <= 0 || h <= 0 {
            return;
        }
        let p = c.colors;
        let d = Canvas::new(c.dc, 96, p);
        let clip = d.clip(b);
        let k = c.dpi as f32 / 96.;
        let compact = (h as f32) < 50. * k || (w as f32) < 400. * k;
        let stale = self.is_stale();
        let data = self.values();
        let titles = ["CPU", "RAM", view.text("DiskActivity"), "GPU"];
        let colors = [0x00a1ae, 0x7036ff, 0xda8400, 0x1891ff];
        let px = |v: f32| v.round_ties_even() as i32;
        // GDI+ GetLogFont rounds fractional point sizes up to a whole pixel.
        let font = |pt: f32| (pt * c.dpi as f32 / 72.).ceil() as i32;
        let label = font(if view.full { 8.5 } else { 9.5 });
        let label_h = d.measure("CPU", label, false, 0).1;
        let bottom = h as f32 - 2. * k;
        let top = if compact { label_h as f32 + 4. * k } else { 27. * k };
        let graph_h = (bottom - top).max(2.);
        let width = w as f32 / 4.;
        let disabled = if p.dark { p.muted } else { rgb(unsafe { GetSysColor(COLOR_GRAYTEXT) }) };
        let fg = if stale {
            disabled
        } else if p.dark || view.full {
            p.text
        } else {
            0x0f2340
        };
        let muted = if stale {
            disabled
        } else if p.dark {
            p.muted
        } else {
            0x5b6979
        };
        for i in 0..4 {
            let column = width * i as f32;
            let inset = if compact { 3. * k } else { (24. * k).min(width * 0.15) };
            let left = column + inset;
            let right = (i + 1) as f32 * width - inset;
            let span = (right - left).max(1.);
            let value = formatted(data[i]);
            if compact {
                d.text(
                    Rect(x + px(left), y, px(span), label_h),
                    &format!("{} {}", titles[i], value),
                    label,
                    false,
                    fg,
                    DT_SINGLELINE | DT_END_ELLIPSIS,
                );
            } else {
                let line = Shape::new(&d, x, y, 1., if p.dark { p.border } else { 0xdee4eb }, 1.).flat();
                line.line(column, k, column, h as f32);
                if i == 3 {
                    line.line((w - 1) as f32, k, (w - 1) as f32, h as f32);
                }
                drop(line);
                d.text(Rect(x + px(left), y, px(span * 0.65), px(22. * k)), titles[i], label, false, muted, LEFT);
                d.text(
                    Rect(x + px(left + span * 0.65), y - px(k), px(span * 0.35), px(22. * k)),
                    &value,
                    font(13.),
                    true,
                    fg,
                    RIGHT,
                );
            }
            Shape::new(&d, x, y, 1., if p.dark { p.border } else { 0xe1e6eb }, 1.)
                .flat()
                .line(left, bottom, right, bottom);
            let n = self.history.len();
            let points: Vec<_> = self
                .history
                .iter()
                .enumerate()
                .filter_map(|(j, row)| {
                    row[i].map(|v| {
                        (
                            if n <= 1 { right } else { left + j as f32 * span / (n - 1) as f32 },
                            bottom - v.clamp(0., 100.) as f32 * graph_h / 100.,
                        )
                    })
                })
                .collect();
            let color = if stale { 0xd3d3d3 } else { colors[i] };
            let s = Shape::new(&d, x, y, 1., color, k * if compact { 1.2 } else { 1.3 }).flat();
            s.graph(&points, bottom, color, compact);
            if data[i].is_some()
                && let Some(&(a, b)) = points.last()
            {
                let r = k * if compact { 1.5 } else { 2.7 };
                s.disc([a - r, b - r, r * 2., r * 2.], color);
            }
        }
        d.unclip(clip);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{accessibility::tests::test_view, preferences::Language};
    use std::ptr::null_mut;
    use windows_sys::Win32::Graphics::Gdi::*;

    #[test]
    fn no_fabricated_samples() {
        let sample = sample(
            &serde_json::json!({"physicalMemoryTotalBytes":4096,"physicalMemoryAvailableBytes":1024,"diskBusyPercent":0}),
        );
        assert_eq!(sample, [None, Some(75.), Some(0.), None]);
        let mut v = test_view();
        v.language = Language::English;
        let c = &mut v.viewer.charts;
        for i in 0..46 {
            c.accept(&serde_json::json!({"cpuPercentTotalMachine":i,"diskBusyPercent":12.5,"gpuPercent":102}));
        }
        assert_eq!(c.history.len(), HISTORY);
        assert_eq!(c.history[0][0], Some(10.));
        assert_eq!(v.viewer.charts.accessible_label(&v), "CPU 45%, RAM —, Disk 13%, GPU 102%");
        v.viewer.charts.measured = Some(Instant::now() - Duration::from_secs(16));
        assert_eq!(v.viewer.charts.accessible_label(&v), v.text("ResourcesUnavailable"));
        assert_eq!(v.viewer.charts.values(), [None; 4]);
    }
    // Offscreen 32-bit bitmap, desktop-independent. Paint never sees a live
    // window, screen, account, profile or remote device.
    pub(crate) fn raster(width: i32, height: i32, dpi: u32, dark: bool, paint: impl FnOnce(&Canvas)) -> Vec<u32> {
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            assert!(!dc.is_null());
            let mut info = BITMAPINFO::default();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biWidth = width;
            info.bmiHeader.biHeight = -height;
            let mut pixels = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut pixels, null_mut(), 0);
            assert!(!bitmap.is_null() && !pixels.is_null());
            let old = SelectObject(dc, bitmap);
            let c = Canvas::new(dc, dpi, Palette::new(dark));
            paint(&c);
            GdiFlush();
            let rgb = std::slice::from_raw_parts(pixels.cast::<u32>(), (width * height) as usize)
                .iter()
                .map(|v| v & 0xffffff)
                .collect();
            drop(c);
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            rgb
        }
    }
    #[test]
    fn original_compact_header_and_stale_graphs() {
        let _drawing = Drawing::start().unwrap();
        for dpi in [96u32, 120, 144] {
            for dark in [false, true] {
                for full in [false, true] {
                    let mut v = test_view();
                    v.language = match dpi {
                        96 => Language::English,
                        120 => Language::French,
                        _ => Language::Spanish,
                    };
                    v.full = full;
                    let (w, h) = if full { (264, 34) } else { (539, 66) };
                    let scale = |n: i32| (n as f32 * dpi as f32 / 96.).round_ties_even() as i32;
                    let (width, height) = (scale(w), scale(h));
                    for i in 0..36 {
                        v.viewer.charts.accept(&serde_json::json!({
                            "cpuPercentTotalMachine":(i*7)%101,"physicalMemoryTotalBytes":100,
                            "physicalMemoryAvailableBytes":(i*3)%80,
                            "diskBusyPercent":if i%3==0{None}else{Some((i*29)%101)},"gpuPercent":(i*5)%99
                        }));
                    }
                    for stale in [false, true] {
                        if stale {
                            v.viewer.charts.stale()
                        }
                        let pixels = raster(width, height, dpi, dark, |c| {
                            c.fill(Rect(0, 0, w, h), if full { c.colors.canvas } else { c.colors.surface });
                            v.viewer.charts.draw_pixels(c, Rect(0, 0, width, height), &v);
                        });
                        assert_eq!(pixels.contains(&0x00a1ae), !stale);
                        assert_eq!(pixels.contains(&0x7036ff), !stale);
                    }
                }
            }
        }
    }
}
