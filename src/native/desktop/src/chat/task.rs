//! A run owns its screenshots and tool history. Only the UI thread can return
//! a current input target. A pending approval is specific to one proposal.
use super::*;
use rd_chat_provider::{Conversation, Step};
use rd_controller::{AssistedAction, Geometry, InputTarget, Session};
use std::{
    path::Path,
    sync::{atomic::AtomicU64, mpsc},
    time::{Duration, Instant},
};

#[derive(Default, Copy, Clone, Debug, Eq, PartialEq)]
pub enum Mode {
    #[default]
    View,
    Ask,
    Auto,
}
impl Mode {
    pub(super) fn load(root: &Path) -> Self {
        match std::fs::read_to_string(root.join("ChatGPT/mode.txt")) {
            Ok(s) if s == "View" => Self::View,
            Ok(s) if s == "Auto" => Self::Auto,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::Auto,
            _ => Self::Ask,
        }
    }
    pub(super) fn save(self, root: &Path) -> std::io::Result<()> {
        let dir = root.join("ChatGPT");
        std::fs::create_dir_all(&dir)?;
        std::fs::write(
            dir.join("mode.txt"),
            match self {
                Self::View => "View",
                Self::Ask => "Ask",
                Self::Auto => "Auto",
            },
        )
    }
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::View => "ViewOnly",
            Self::Ask => "ChatAsk",
            Self::Auto => "ChatAuto",
        }
    }
}

pub(super) struct Proposal {
    id: u64,
    action: Arc<AssistedAction>,
    image: (u32, u32),
    approval: Option<Arc<AtomicBool>>,
}
impl Chat {
    pub(crate) fn selected_mode(&self, mode: Mode) -> bool {
        self.effective_mode() == mode
    }
    pub(super) fn effective_mode(&self) -> Mode {
        if self.allowed { self.mode } else { Mode::View }
    }
    pub(super) fn approval(&self) -> Option<(u64, &'static str)> {
        let p = self.proposal.as_ref()?;
        p.approval.as_ref().map(|_| (p.id, p.action.approval))
    }
    pub(super) fn approve(&mut self, id: u64) {
        if let Some(p) = self.proposal.as_mut().filter(|p| p.id == id)
            && let Some(flag) = p.approval.take()
        {
            flag.store(true, Ordering::Release);
        }
    }
    pub(crate) fn paint_marker(&self, c: &Canvas, b: Rect) {
        let Some(p) = &self.proposal else { return };
        let Some(start) = p.action.start else { return };
        let (w, h) = (p.image.0 as f32, p.image.1 as f32);
        let zoom = (b.2 as f32 / w).min(b.3 as f32 / h);
        let point = |(x, y): (u32, u32)| {
            (
                (b.2 as f32 - w * zoom) / 2. + x as f32 * zoom,
                (b.3 as f32 - h * zoom) / 2. + y as f32 * zoom,
            )
        };
        let (x, y) = point(start);
        let save = c.clip(b);
        for (color, width) in [(0, 5.), (0x00ffff, 3.)] {
            let pen = Shape::new(c, b.0, b.1, 1., color, width);
            pen.ellipse(x - 12., y - 12., 24., 24.);
            if let Some(end) = p.action.end {
                let (u, v) = point(end);
                pen.line(x, y, u, v);
                let angle = (v - y).atan2(u - x);
                for a in [angle - 0.5, angle + 0.5] {
                    pen.line(u, v, u - 10. * a.cos(), v - 10. * a.sin());
                }
            }
        }
        c.unclip(save);
    }
}

pub(super) struct Sample {
    frame: rd_video::Frame,
    layout: Geometry,
    target: Option<InputTarget>,
    sequence: i64,
}
impl Sample {
    pub(super) fn from(pic: &crate::playback::Picture) -> Self {
        Self {
            frame: pic.frame.clone(),
            layout: pic.geometry.clone(),
            target: pic.input_target.clone(),
            sequence: pic.sequence,
        }
    }
    fn matches(&self, new: &Self, action: Option<(&AssistedAction, (u32, u32))>) -> bool {
        if self.layout != new.layout {
            return false;
        }
        if action.is_some_and(|(a, _)| a.wait_only()) {
            return true;
        }
        let (w, h) = (self.frame.width, self.frame.height);
        if (w, h) != (new.frame.width, new.frame.height) {
            return false;
        }
        let (iw, ih) = action.map_or((w, h), |(_, size)| size);
        let changed = |l: u32, t: u32, r: u32, b: u32| {
            let (mut different, mut samples) = (0, 0);
            for y in (t..b).step_by(((b - t) / 24).max(1) as usize) {
                for x in (l..r).step_by(((r - l) / 32).max(1) as usize) {
                    let i = 4 * ((y * h / ih) * w + x * w / iw) as usize;
                    let delta: u32 = (i..i + 3)
                        .map(|p| u32::from(self.frame.pixels()[p].abs_diff(new.frame.pixels()[p])))
                        .sum();
                    different += u32::from(delta > 100);
                    samples += 1;
                }
            }
            different * 16 > samples
        };
        !changed(0, 0, iw, ih)
            && action.is_none_or(|(a, _)| {
                [a.start, a.end].into_iter().flatten().all(|(x, y)| {
                    !changed(
                        x.saturating_sub(24),
                        y.saturating_sub(24),
                        (x + 24).min(iw),
                        (y + 24).min(ih),
                    )
                })
            })
    }
}
enum Display {
    Keep,
    Clear,
    Retry,
    Propose(String, Proposal),
}
pub(super) struct Inspection {
    display: Display,
    reply: mpsc::Sender<Sample>,
}
impl App {
    pub(super) fn chat_can_control(&self) -> bool {
        let v = &self.view;
        !self.view_only
            && !v.viewer.view_only
            && !self.local.viewer_busy
            && !v.modal
            && v.dropdown.is_none()
            && v.viewer.prefs.control
            && v.viewer.input_allowed
            && !v.viewer.sign_in
            && unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() }
                == self.hwnd
            && self.playback.as_ref().is_some_and(|p| {
                !p.session.reconnecting()
                    && self.chat_frame().is_some_and(|pic| {
                        p.last_drawn.is_some_and(|(epoch, _)| epoch == p.epoch)
                            && pic
                                .input_target
                                .as_ref()
                                .is_some_and(|t| !t.is_sign_in() && p.session.current_input_view(t))
                    })
            })
    }
    pub(super) fn inspect_chat(&mut self, inspection: Inspection) {
        let Some(sample) = self.chat_frame().map(Sample::from) else {
            return;
        };
        let chat = &mut self.view.chat;
        let lang = self.view.language;
        match inspection.display {
            Display::Keep => {}
            Display::Clear => chat.proposal = None,
            Display::Retry => {
                chat.proposal = None;
                chat.message(lang.text("ChatRetrying").into(), false, true);
            }
            Display::Propose(mut text, p) => {
                if text.trim().is_empty() {
                    text = lang.text("ChatNext").into();
                }
                if let Some(literal) = &p.action.text {
                    text.push('\n');
                    text.push_str(
                        &lang
                            .text(if p.action.approval == "ChatAllowKey" {
                                "ChatKey"
                            } else {
                                "ChatType"
                            })
                            .replace("{0}", literal),
                    );
                }
                chat.message(text, false, false);
                chat.proposal = Some(p);
            }
        }
        let _ = inspection.reply.send(sample);
    }
}

pub(super) struct Run {
    pub(super) tx: mpsc::Sender<Event>,
    pub(super) generation: i64,
    pub(super) phone: bool,
    pub(super) mode: Mode,
    pub(super) session: Session,
    pub(super) ticket: Arc<AtomicBool>,
}
pub(super) enum TaskError {
    Provider(Error),
    NoScreen,
    Unconfirmed,
}
impl From<Error> for TaskError {
    fn from(value: Error) -> Self {
        Self::Provider(value)
    }
}
type TaskResult<T> = Result<T, TaskError>;
impl Run {
    fn check(&self) -> TaskResult<()> {
        if self.ticket.load(Ordering::Acquire) {
            Err(Error::Cancelled.into())
        } else {
            Ok(())
        }
    }
    fn sleep(&self, ms: u64) -> TaskResult<()> {
        let end = Instant::now() + Duration::from_millis(ms);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            self.check()?;
            thread::sleep(left.min(Duration::from_millis(50)));
        }
        self.check()
    }
    fn capture(&self, display: Display) -> TaskResult<Sample> {
        self.check()?;
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Event::Chat(
                self.generation,
                Reply {
                    ticket: self.ticket.clone(),
                    outcome: Outcome::Inspect(Inspection { display, reply: tx }),
                },
            ))
            .map_err(|_| Error::Cancelled)?;
        let sample = rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| Error::Cancelled)?;
        self.check()?;
        Ok(sample)
    }
    fn settled(&self, mut delay: u64) -> TaskResult<Sample> {
        let mut before = self.capture(Display::Keep)?;
        loop {
            self.sleep(delay.max(350))?;
            let frame = self.capture(Display::Keep)?;
            if before.matches(&frame, None) {
                return Ok(frame);
            }
            if delay == 0 {
                self.capture(Display::Retry)?;
            }
            delay = 350;
            before = frame;
        }
    }

    fn ready(
        &self,
        seen: &Sample,
        step: Step,
        action: Arc<AssistedAction>,
    ) -> TaskResult<Option<Sample>> {
        let image = step.image;
        let current = |display| -> TaskResult<_> {
            let now = self.capture(display)?;
            // A focus or transport handoff can replace the grant without
            // changing a single pixel. Never carry an approval across it.
            if !seen
                .target
                .as_ref()
                .is_some_and(|t| self.session.current_input_view(t))
            {
                return Err(TaskError::NoScreen);
            }
            Ok(seen.matches(&now, Some((&action, image))).then_some(now))
        };
        if current(Display::Keep)?.is_none() {
            return Ok(None);
        }
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let approval = (!action.wait_only() && (self.mode == Mode::Ask || action.sensitive))
            .then(|| Arc::new(AtomicBool::new(false)));
        let proposal = Proposal {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            action: action.clone(),
            image,
            approval: approval.clone(),
        };
        let shown = current(Display::Propose(step.text, proposal))?;
        if shown.is_none() || action.wait_only() {
            return Ok(shown);
        }
        if let Some(flag) = approval {
            while !flag.load(Ordering::Acquire) {
                self.sleep(350)?;
                if current(Display::Keep)?.is_none() {
                    return Ok(None);
                }
            }
        } else {
            self.sleep(500)?;
        }
        current(Display::Clear)
    }
    fn wait_frame(&self) -> TaskResult<()> {
        let after = self.capture(Display::Keep)?;
        self.sleep(250)?;
        let frame = self.capture(Display::Keep)?;
        if frame.sequence != after.sequence {
            return Ok(());
        }
        if !self.phone {
            self.session
                .refresh_assisted_frame(frame.target.as_ref().ok_or(TaskError::NoScreen)?)
                .map_err(|_| TaskError::NoScreen)?;
        }
        let limit = Instant::now() + Duration::from_secs(5);
        while Instant::now() < limit {
            self.sleep(100)?;
            if self.capture(Display::Keep)?.sequence != after.sequence {
                return Ok(());
            }
        }
        Err(TaskError::NoScreen)
    }
    pub(super) fn answer(
        &self,
        provider: &Provider,
        text: &str,
        previous: &[(String, String)],
        mut seen: Sample,
    ) -> TaskResult<String> {
        let mut conversation =
            Conversation::new(text, previous, self.phone, self.mode != Mode::View)?;
        let mut retry = 0;
        loop {
            self.check()?;
            let reply = provider.ask(&mut conversation, seen.frame.clone(), &self.ticket)?;
            let Some(arguments) = &reply.arguments else {
                self.capture(Display::Clear)?;
                return Ok(reply.text);
            };
            let action = Arc::new(
                AssistedAction::parse(arguments, self.phone, &seen.layout, reply.image)
                    .ok_or(Error::InvalidReply)?,
            );
            if let Some(now) = self.ready(&seen, reply, action.clone())? {
                if !action.wait_only() {
                    self.check()?;
                    let target = now.target.as_ref().ok_or(TaskError::NoScreen)?;
                    self.session
                        .send_assisted_action(target, &action, &self.ticket)
                        .map_err(|_| TaskError::Unconfirmed)?;
                    self.wait_frame()?;
                }
                conversation.complete(false, action.wait_only())?;
                retry = 0;
                self.sleep(if self.phone || action.wait_only() {
                    600
                } else {
                    250
                })?;
            } else {
                conversation.complete(true, false)?;
                retry = (retry * 2).clamp(350, 30_000);
                self.capture(Display::Retry)?;
            }
            seen = self.settled(retry)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn existing_preferences_survive_and_input_denial_forces_view() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        assert_eq!(Mode::load(&root), Mode::Auto);
        for mode in [Mode::Ask, Mode::Auto, Mode::View] {
            mode.save(&root).unwrap();
            let mut chat = Chat {
                mode: Mode::load(&root),
                ..Chat::default()
            };
            assert!(chat.selected_mode(Mode::View));
            chat.allowed = true;
            assert!(chat.selected_mode(mode));
        }
        std::fs::write(root.join("ChatGPT/mode.txt"), "bad").unwrap();
        assert_eq!(Mode::load(&root), Mode::Ask);
        std::fs::remove_file(root.join("ChatGPT/mode.txt")).unwrap();
        std::fs::remove_dir(root.join("ChatGPT")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn approval_expires_on_target_or_layout_change() {
        let sample = |data: Vec<u8>| Sample {
            frame: rd_video::Frame::from_bgra(640, 480, data).unwrap(),
            layout: Geometry {
                x: 0,
                y: 0,
                width: 640,
                height: 480,
                layout_id: "primary".into(),
            },
            target: None,
            sequence: 1,
        };
        let seen = sample(vec![0; 640 * 480 * 4]);
        let mut data = seen.frame.pixels().to_vec();
        for y in 72..94 {
            data[(y * 640 + 72) * 4..(y * 640 + 94) * 4].fill(255);
        }
        let mut now = sample(data);
        let click = AssistedAction::parse(
            r#"{"kind":"click","x":80,"y":80,"sensitive":false}"#,
            false,
            &seen.layout,
            (640, 480),
        )
        .unwrap();
        assert!(seen.matches(&now, None));
        assert!(!seen.matches(&now, Some((&click, (640, 480)))));
        now.layout.layout_id = "other".into();
        assert!(!seen.matches(&now, None));
        let flag = Arc::new(AtomicBool::new(false));
        let mut chat = Chat {
            proposal: Some(Proposal {
                id: 5,
                action: Arc::new(click),
                image: (640, 480),
                approval: Some(flag.clone()),
            }),
            ..Default::default()
        };
        chat.approve(4);
        assert!(!flag.load(Ordering::Acquire));
        chat.clear();
        chat.approve(5);
        assert!(!flag.load(Ordering::Acquire));
    }
}
