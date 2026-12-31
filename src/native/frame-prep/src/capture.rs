//! One native sender owns its most recent frame for dirty-region comparison.
use std::io;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Size {
    pub width: i32,
    pub height: i32,
}

impl Size {
    pub fn bytes(self) -> Option<usize> {
        if self.width <= 0 || self.height <= 0 {
            return None;
        }
        Some(self.width.checked_mul(self.height)?.checked_mul(4)? as usize)
    }

    /// Keep nearest-even scaling and the H.264 even-dimension guarantee.
    pub fn target(self, max_width: i32, video: bool) -> io::Result<Self> {
        self.bytes().ok_or(io::ErrorKind::InvalidInput)?;
        let align = |n: i32| if video { (n & !1).max(2) } else { n };
        let width = align(if max_width <= 0 {
            self.width
        } else {
            self.width.min(max_width.clamp(320, 3840))
        });
        let height =
            align((self.height as f64 * width as f64 / self.width as f64).round_ties_even() as i32);
        let target = Self { width, height };
        target.bytes().ok_or(io::ErrorKind::InvalidInput)?;
        Ok(target)
    }
}

#[derive(Default)]
pub(crate) struct Baseline {
    size: Option<Size>,
    layout: String,
    pixels: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Full,
    Unchanged,
    Patch([i32; 4]),
}

impl Baseline {
    pub fn update(&mut self, size: Size, layout: &str, pixels: &[u8]) -> io::Result<Change> {
        let compare = self.size == Some(size) && self.layout == layout;
        self.size = None;
        if size.bytes() != Some(pixels.len()) || layout.is_empty() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if self.pixels.len() != pixels.len() {
            self.pixels
                .try_reserve_exact(pixels.len().saturating_sub(self.pixels.len()))
                .map_err(|_| io::ErrorKind::OutOfMemory)?;
            self.pixels.resize(pixels.len(), 0);
        }
        let mut bounds = [0; 4];
        // The two equally sized BGRA buffers are disjoint and tightly packed.
        let result = unsafe {
            crate::region::update(
                pixels.as_ptr(),
                size.width * 4,
                (size.width, size.height),
                self.pixels.as_mut_ptr(),
                size.width * size.height,
                i32::from(compare),
                &mut bounds,
            )
        };
        let change = match result {
            0 => Change::Full,
            1 => Change::Unchanged,
            2 => Change::Patch(bounds),
            _ => return Err(io::ErrorKind::InvalidData.into()),
        };
        if !compare {
            self.layout.clear();
            self.layout.push_str(layout);
        }
        self.size = Some(size);
        Ok(change)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn region_baseline_does_not_cross_layouts_or_failed_copies() -> io::Result<()> {
        let mut frame = vec![0; 64 * 32 * 4];
        let size = Size {
            width: 64,
            height: 32,
        };
        let mut baseline = Baseline::default();
        assert_eq!(baseline.update(size, "A", &frame)?, Change::Full);
        let original = baseline.pixels.as_ptr();
        assert_eq!(baseline.update(size, "A", &frame)?, Change::Unchanged);
        frame[12] = 8;
        assert_eq!(
            baseline.update(size, "A", &frame)?,
            Change::Patch([0, 0, 16, 16])
        );
        assert_eq!(baseline.update(size, "B", &frame)?, Change::Full);
        assert!(baseline.update(size, "B", &frame[..4]).is_err());
        assert_eq!(baseline.update(size, "B", &frame)?, Change::Full);
        assert_eq!(baseline.pixels.as_ptr(), original);
        Ok(())
    }

    #[test]
    fn rejects_overflow_and_preserves_even_rounding() {
        assert_eq!(
            Size {
                width: 65536,
                height: 65536
            }
            .bytes(),
            None
        );
        let source = Size {
            width: 640,
            height: 481,
        };
        assert_eq!(source.target(320, false).unwrap().height, 240);
        assert_eq!(
            source.target(323, true).unwrap(),
            Size {
                width: 322,
                height: 242
            }
        );
    }
}
