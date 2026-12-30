//! A Windows progress image is display-only. It has no input target, desktop
//! geometry, clipboard state, frame sequence or route into the live picture.
use rd_controller::{Frame as Packet, WindowsProgress};
use rd_video::Frame;
use std::{
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

pub(super) struct Preview {
    pub frame: Frame,
    pub received: Instant,
    window: Weak<()>,
    can_hold: bool,
}

impl Preview {
    pub fn visible(&self, now: Instant, initial: bool) -> bool {
        let limit = if initial || !self.can_hold {
            Duration::from_millis(500)
        } else {
            Duration::from_secs(6)
        };
        self.window.strong_count() != 0
            && now
                .checked_duration_since(self.received)
                .is_some_and(|age| age < limit)
    }
}

// Only the authenticated stream worker owns the strong reference. A new
// handoff, stream restart or worker exit invalidates even a queued image.
#[derive(Default)]
pub(super) struct Handoff {
    window: Option<Arc<()>>,
    switching: bool,
    progress: Option<WindowsProgress>,
    offered: bool,
}
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Sample {
    Live,
    Unverified,
    BlankSignIn { keep_preview: bool },
}

fn progress(packet: &Packet) -> Option<WindowsProgress> {
    if !packet.transition
        || packet.desktop_generation <= 0
        || !packet.signed_out
        || packet.input_target.is_some()
        || packet.h264
        || packet.jpeg_regions
    {
        return None;
    }
    packet.windows_progress
}

impl Handoff {
    /// Return true when the compositor must clear its current image. A
    /// replacement decoder can start before its first non-blank image.
    pub fn control(&mut self, packet: &Packet) -> bool {
        match packet.control.as_str() {
            "desktop_switching" => {
                if !self.switching || self.progress == Some(WindowsProgress::CurrentSource) {
                    *self = Self {
                        window: Some(Arc::new(())),
                        switching: true,
                        ..Default::default()
                    };
                }
                self.progress = None;
            }
            "transition_video" if self.switching => {
                self.progress = progress(packet);
                if self.progress.is_none() {
                    *self = Self::default();
                }
            }
            // Only the decoder changes. The existing picture and its
            // original expiry are still tied to the same live source.
            "codec_changed" if !self.switching => return false,
            "stream_geometry" if self.progress != Some(WindowsProgress::CurrentSource) => {
                self.switching = false;
                self.progress = None;
            }
            _ => *self = Self::default(),
        }
        !self.offered
    }
    pub fn preview(&mut self, packet: &Packet, frame: Frame) -> Option<Preview> {
        let received = packet.received_at?;
        if !self.switching
            || packet.kind != 1
            || self.progress.is_none()
            || self.progress != progress(packet)
            || !frame.has_visible_pixels()
        {
            return None;
        }
        let preview = Preview {
            frame,
            received,
            window: Arc::downgrade(self.window.as_ref()?),
            can_hold: self.progress != Some(WindowsProgress::CurrentSource),
        };
        if !preview.visible(Instant::now(), true) {
            return None;
        }
        self.offered = true;
        Some(preview)
    }
    pub fn replace(&mut self, packet: &Packet, frame: &Frame) -> Sample {
        if self.switching
            || packet.transition
            || packet.windows_progress.is_some()
            || packet.signed_out
                && (packet.desktop_generation <= 0
                    || packet.input_target.as_ref().is_some_and(|target| !target.is_sign_in())
                    || packet.received_at.is_none())
        {
            *self = Self::default();
            return Sample::Unverified;
        }
        // A genuine user desktop may intentionally contain nothing but
        // black. The special withholding rule only covers Windows sign-in.
        if packet.signed_out && !frame.has_visible_pixels() {
            return Sample::BlankSignIn {
                keep_preview: self.offered,
            };
        }
        *self = Self::default();
        Sample::Live
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(value: u8) -> Frame {
        Frame::from_bgra(4, 4, vec![value; 64]).unwrap()
    }
    fn control(kind: &str) -> Packet {
        Packet {
            kind: 3,
            control: kind.to_owned(),
            desktop_generation: 8,
            ..Default::default()
        }
    }
    fn start(progress: Option<WindowsProgress>) -> (Handoff, Packet) {
        let mut h = Handoff::default();
        assert!(h.control(&control("desktop_switching")));
        let mut packet = control("transition_video");
        packet.transition = true;
        packet.signed_out = true;
        packet.windows_progress = progress;
        h.control(&packet);
        packet.kind = 1;
        packet.received_at = Some(Instant::now());
        (h, packet)
    }
    fn signed_out() -> Packet {
        Packet {
            kind: 1,
            desktop_generation: 9,
            signed_out: true,
            received_at: Some(Instant::now()),
            ..Default::default()
        }
    }
    #[test]
    fn only_a_fresh_verified_progress_image_survives_the_decoder_switch() {
        for label in [WindowsProgress::Welcome, WindowsProgress::SigningOut] {
            let (mut h, p) = start(Some(label));
            let preview = h.preview(&p, image(255)).unwrap();
            let at = |ms| p.received_at.unwrap() + Duration::from_millis(ms);
            assert!(preview.visible(at(499), true));
            assert!(!preview.visible(at(500), true));
            assert!(!h.control(&control("stream_geometry")));
            let current = signed_out();
            assert_eq!(
                h.replace(&current, &image(0)),
                Sample::BlankSignIn { keep_preview: true }
            );
            assert!(preview.visible(at(5999), false));
            assert!(!preview.visible(at(6000), false));
            assert_eq!(h.replace(&current, &image(255)), Sample::Live);
            assert!(!preview.visible(at(501), false));
        }
    }
    #[test]
    fn blank_sign_in_requests_repaint_without_reviving_a_desktop() {
        let mut h = Handoff::default();
        let mut packet = signed_out();
        assert_eq!(
            h.replace(&packet, &image(0)),
            Sample::BlankSignIn {
                keep_preview: false
            }
        );
        packet.desktop_generation = 0;
        assert_eq!(h.replace(&packet, &image(255)), Sample::Unverified);
        packet.signed_out = false;
        assert_eq!(h.replace(&packet, &image(0)), Sample::Live);
    }
    #[test]
    fn unknown_desktop_stale_blank_and_cross_handoff_frames_never_extend_a_preview() {
        let (mut h, p) = start(None);
        assert!(h.preview(&p, image(255)).is_none());
        let (mut h, mut p) = start(Some(WindowsProgress::Welcome));
        assert!(h.preview(&p, image(0)).is_none());
        p.signed_out = false;
        assert!(h.preview(&p, image(255)).is_none());
        p.signed_out = true;
        p.received_at = Some(Instant::now() - Duration::from_secs(1));
        assert!(h.preview(&p, image(255)).is_none());
        for boundary in ["desktop_switching", "desktop_unavailable", "stream_started"] {
            let (mut h, p) = start(Some(WindowsProgress::SigningOut));
            let old = h.preview(&p, image(255)).unwrap();
            h.control(&control("stream_geometry"));
            assert!(h.control(&control(boundary)));
            assert!(!old.visible(Instant::now(), false));
        }
        let (mut h, p) = start(Some(WindowsProgress::Welcome));
        let old = h.preview(&p, image(255)).unwrap();
        drop(h);
        assert!(!old.visible(Instant::now(), false));
    }
    #[test]
    fn a_replacement_console_is_display_only_and_never_held_across_sources() {
        assert!(!Handoff::default().control(&control("codec_changed")));
        for boundary in [
            "desktop_switching",
            "stream_geometry",
            "desktop_unavailable",
            "codec_changed",
        ] {
            let (mut h, p) = start(Some(WindowsProgress::CurrentSource));
            let image = h.preview(&p, image(255)).unwrap();
            let at = p.received_at.unwrap();
            assert!(image.visible(at, true));
            assert!(image.visible(at + Duration::from_millis(499), false));
            assert!(!image.visible(at + Duration::from_millis(500), false));
            assert!(h.control(&control(boundary)));
            assert!(!image.visible(at, false));
        }
    }
}
