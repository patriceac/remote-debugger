//! Sender for bounded user interactions in a focused, visible viewer. The
//! native receiver enforces the grant, layout and active desktop as usual.
use super::{Desktop, Session, State};
use crate::{Frame, Geometry, denied, invalid, relay::expired, transport::Channel, wire};
use serde_json::{Value, json};
use std::{io, time::Duration};
use tokio::{
    sync::{Mutex, watch},
    time::{Instant, timeout},
};
use uuid::Uuid;

mod assisted;
pub use assisted::AssistedAction;

// Keep the public permission error unchanged. The local journal distinguishes
// a negative acknowledgement from failures before an event reached the peer.
#[derive(Debug)]
struct Declined;

impl std::fmt::Display for Declined {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&denied(), f)
    }
}
impl std::error::Error for Declined {}

pub fn input_declined(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|e| e.is::<Declined>())
}

fn check_ack(result: &Value) -> io::Result<()> {
    if result["applied"] == false {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, Declined));
    }
    if result["sent"] != true {
        return Err(denied());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// The five Android commands in the original viewer's Phone controls menu.
/// These use the same live input capability and phone-side touch consent.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PhoneAction {
    Back,
    Home,
    Overview,
    Notifications,
    QuickSettings,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputEvent {
    Phone(PhoneAction),
    KeepAlive,
    SecureAttention,
    Move {
        x: i32,
        y: i32,
    },
    Down {
        x: i32,
        y: i32,
        button: MouseButton,
    },
    Up {
        x: i32,
        y: i32,
        button: MouseButton,
    },
    Wheel {
        x: i32,
        y: i32,
        delta: i32,
    },
    Key {
        virtual_key: u16,
        down: bool,
        extended: bool,
    },
    /// One printable result from the viewer's Windows keyboard layout.
    Characters([u16; 8]),
    Pointer,
    PointerLeave,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct View {
    stream: Uuid,
    sign_in: bool,
    revision: u64,
    live: bool,
    release: FocusRelease,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum FocusRelease {
    #[default]
    None,
    Released,
    RefreshRequested,
}

/// Opaque capability for one successfully presented layout. Store the target
/// alongside the corresponding decoded picture and discard them together.
#[derive(Clone, Debug)]
pub struct InputTarget {
    view: View,
    desktop: i64,
    layout: Geometry,
    displayed: Instant,
}

impl InputTarget {
    pub fn is_sign_in(&self) -> bool {
        self.view.sign_in
    }

    // An authenticated unchanged-desktop notice can keep an already valid
    // picture current. It cannot create an input grant or restore one that
    // was lost on focus, desktop, layout, permission or stream changes.
    fn renew(&mut self, frame: &mut Frame, view: View, d: &Desktop) -> bool {
        let video_only = view.release != FocusRelease::None
            && !view.live
            && self.view.live
            && self.view.stream == view.stream
            && self.view.revision.wrapping_add(1) == view.revision;
        if (self.view != view && !video_only)
            || view.stream.is_nil()
            || d.android
            || d.sign_in != self.view.sign_in
            || !d.ready
            || d.permits_input() != self.view.live
            || self.desktop != d.generation
            || self.desktop != frame.desktop_generation
            || self.layout != frame.geometry
            || frame.signed_out != d.sign_in
            || frame.transition
            || frame.control != "stream_idle"
            || self.displayed.elapsed() >= Duration::from_secs(3)
        {
            return false;
        }
        self.displayed = Instant::now();
        frame.input_target = view.live.then(|| self.clone());
        true
    }

    fn payload(&self, event: InputEvent, phone: bool) -> io::Result<Value> {
        use InputEvent::*;
        let g = &self.layout;
        let (x, y) = match event {
            KeepAlive if !phone => return Ok(json!({"kind":"keepAlive"})),
            SecureAttention if !phone && !self.is_sign_in() => {
                return Ok(json!({"kind":"secureAttention"}));
            }
            KeepAlive | SecureAttention => return Err(denied()),
            Phone(action) => {
                if !phone {
                    return Err(denied());
                }
                return Ok(json!({"kind":"system","action":action}));
            }
            Key {
                virtual_key,
                down,
                extended,
            } => {
                if !(8..=254).contains(&virtual_key) {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                return Ok(
                    json!({"kind":if down{"keyDown"}else{"keyUp"},"virtualKey":virtual_key,"extended":extended}),
                );
            }
            Characters(units) => {
                let end = units.iter().rposition(|u| *u != 0).map_or(0, |i| i + 1);
                let text =
                    String::from_utf16(&units[..end]).map_err(|_| io::ErrorKind::InvalidInput)?;
                if phone || text.is_empty() || text.chars().any(char::is_control) {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                return Ok(json!({"kind":"text","text":text}));
            }
            Pointer | PointerLeave => {
                if phone {
                    return Err(denied());
                }
                return Ok(
                    json!({"kind":if event==Pointer{"pointer"}else{"pointerLeave"},"layoutId":g.layout_id}),
                );
            }
            Move { x, y } | Down { x, y, .. } | Up { x, y, .. } | Wheel { x, y, .. } => (x, y),
        };
        if !(g.x..g.x + g.width).contains(&x) || !(g.y..g.y + g.height).contains(&y) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let (kind, button, delta) = match event {
            Move { .. } => ("move", MouseButton::Left, 0),
            Down { button, .. } => ("down", button, 0),
            Up { button, .. } => ("up", button, 0),
            Wheel { delta, .. } if delta != 0 => {
                ("wheel", MouseButton::Left, delta.clamp(-1200, 1200))
            }
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        };
        let button = match button {
            MouseButton::Left => "left",
            MouseButton::Right => "right",
            MouseButton::Middle => "middle",
        };
        Ok(
            json!({"kind":kind,"x":x,"y":y,"layoutId":g.layout_id,"button":button,"delta":delta,"sharedPointer":!phone}),
        )
    }
}

impl Desktop {
    pub(super) fn permits_input(&self) -> bool {
        self.ready
            // Only the Windows service can attest a live sign-in surface.
            // Windows RD 0.12.7 omits inputAllowed. An explicit denial wins.
            && (!self.sign_in || (!self.android && self.follows && self.generation > 0
                && self.restricted && self.report["desktopReady"] == true
                && self.report["controllerBinarySha256"].as_str().is_some_and(|id|
                    id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit()))))
            && match self.report.get("inputAllowed") {
                Some(v) => v == true,
                None => !self.android,
            }
    }
}

struct Link {
    channel: Channel,
    view: View,
    batches: bool,
    last_used: Instant,
}

pub(super) struct Viewer {
    active: watch::Sender<View>,
    link: Mutex<Option<Link>>,
}

impl Default for Viewer {
    fn default() -> Self {
        Self {
            active: watch::channel(View::default()).0,
            link: Mutex::new(None),
        }
    }
}

impl Viewer {
    fn owns_input(&self, target: &InputTarget) -> bool {
        target.view.live && target.view == *self.active.borrow()
    }

    pub(super) fn reset(&self, stream: Option<Uuid>, close: bool) {
        self.invalidate(stream, close, false);
    }

    fn invalidate(&self, stream: Option<Uuid>, close: bool, focus_lost: bool) {
        let changed = self.active.send_if_modified(|v| {
            if stream.is_some_and(|id| v.stream != id) || (focus_lost && !v.live) {
                return false;
            }
            if close {
                v.stream = Uuid::nil();
            }
            v.revision = v.revision.wrapping_add(1);
            v.live = false;
            v.release = if focus_lost {
                FocusRelease::Released
            } else {
                FocusRelease::None
            };
            true
        });
        if changed {
            // The receiver releases all held buttons/keys whenever this input
            // socket closes. An in-flight sender observes the same epoch change
            // and drops the socket it temporarily owns, without replay.
            if let Ok(mut link) = self.link.try_lock() {
                link.take();
            }
        }
    }

    pub(super) fn observe(&self, previous: &Desktop, current: &Desktop) {
        if !previous.same(current) || previous.permits_input() != current.permits_input() {
            self.reset(None, false);
        }
    }

    pub(super) fn stop(&self) {
        self.reset(None, true);
    }

    pub(super) fn stream_id(&self) -> io::Result<Uuid> {
        let view = *self.active.borrow();
        if view.stream.is_nil() || !view.live || view.sign_in {
            return Err(denied());
        }
        Ok(view.stream)
    }

    pub(super) async fn changed_stream(&self, expected: Uuid) -> io::Error {
        let mut reader = self.active.subscribe();
        while reader.borrow_and_update().stream == expected {
            if reader.changed().await.is_err() {
                break;
            }
        }
        io::ErrorKind::Interrupted.into()
    }
}

pub(crate) struct Viewing<'a> {
    state: &'a State,
    id: Uuid,
    previous: Option<InputTarget>,
}

impl<'a> Viewing<'a> {
    pub(crate) fn begin(state: &'a State) -> Self {
        let id = Uuid::new_v4();
        state.viewer.stop();
        state.viewer.active.send_replace(View {
            stream: id,
            ..Default::default()
        });
        Self {
            state,
            id,
            previous: None,
        }
    }
    pub(crate) fn clear(&mut self) {
        self.previous = None;
        self.state.viewer.reset(Some(self.id), false);
    }
    // The Windows receiver classifies screen.refresh as a video operation.
    // Only the owner of the current service stream may request a new sample.
    // A reply supplies no pixels and never creates an input or tools grant.
    pub(crate) async fn refresh_sample(&self, generation: i64, sign_in: bool) {
        let state = self.state;
        let desktop = state.desktop.borrow().clone();
        if state.require_owner().is_err()
            || state.viewer.active.borrow().stream != self.id
            || generation <= 0
            || desktop.generation != generation
            || !desktop.ready
            || !desktop.follows
            || desktop.android
            || desktop.sign_in != sign_in
            || (!sign_in && desktop.require_tools().is_err())
        {
            return;
        }
        tokio::select! {
            biased;
            _ = state.viewer.changed_stream(self.id) => (),
            _ = state.lost(&desktop) => (),
            _ = state.request_sample(&desktop) => (),
        }
    }
    pub(crate) fn idle(&mut self, frame: &mut Frame) -> bool {
        let current = *self.state.viewer.active.borrow();
        let d = self.state.desktop.borrow();
        if current.stream == self.id
            && self
                .previous
                .as_mut()
                .is_some_and(|p| p.renew(frame, current, &d))
        {
            return true;
        }
        self.previous = None;
        false
    }
    pub(crate) fn observe(&mut self, frame: &mut Frame) -> io::Result<()> {
        self.previous = None;
        let d = self.state.desktop.borrow();
        let viewer = &self.state.viewer;
        if viewer.active.borrow().stream != self.id {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if frame.transition
            || frame.signed_out != d.sign_in
            || frame.desktop_generation != d.generation
            || !d.ready
            || (d.sign_in && (frame.received_at.is_none() || frame.windows_progress.is_some()))
        {
            if viewer.active.borrow().live {
                self.clear();
            }
            return Ok(());
        }
        let permitted = d.permits_input();
        viewer.active.send_if_modified(|v| {
            if v.stream != self.id || (v.live == permitted && v.sign_in == d.sign_in) {
                return false;
            }
            v.sign_in = d.sign_in;
            v.live = permitted;
            v.release = FocusRelease::None;
            true
        });
        let view = *viewer.active.borrow();
        if view.stream == self.id && view.live == permitted {
            let target = InputTarget {
                view,
                desktop: d.generation,
                layout: frame.geometry.clone(),
                displayed: Instant::now(),
            };
            if permitted {
                frame.input_target = Some(target.clone());
            }
            self.previous = Some(target);
        }
        Ok(())
    }
}

impl Drop for Viewing<'_> {
    fn drop(&mut self) {
        self.state.viewer.reset(Some(self.id), true);
    }
}

impl State {
    fn input_ready(&self, target: &InputTarget, desktop: &Desktop) -> io::Result<()> {
        self.require_owner()?;
        self.current(desktop)?;
        if !desktop.permits_input() || !self.desktop.borrow().permits_input() {
            return Err(denied());
        }
        if !target.view.live
            || target.view.sign_in != desktop.sign_in
            || target.view != *self.viewer.active.borrow()
            || desktop.generation != target.desktop
            || target.displayed.elapsed() >= Duration::from_secs(3)
        {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "The displayed picture is no longer current.",
            ));
        }
        Ok(())
    }

    async fn dispatch_input(
        &self,
        target: &InputTarget,
        desktop: &Desktop,
        mut events: Vec<Value>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<Value> {
        let mut holder = self.viewer.link.lock().await;
        self.input_ready(target, desktop)?;
        let mut link = if let Some(link) = holder.take().filter(|l| {
            l.view == target.view
                && (!desktop.android || l.last_used.elapsed() < Duration::from_secs(30))
        }) {
            link
        } else {
            let (mut channel, _) = self.route.open(false).await?;
            self.input_ready(target, desktop)?;
            let mut request = self.request("ui.input.open", json!({}), 5)?;
            request.desktop_generation = desktop.generation;
            wire::send(&mut channel, &request).await?;
            let reply = wire::reply(&mut channel, &request.id).await?;
            if reply["ready"] != true {
                return Err(invalid("Input channel was not confirmed."));
            }
            Link {
                channel,
                view: target.view,
                batches: reply["inputBatches"] == true,
                last_used: Instant::now(),
            }
        };
        if events.len() > 1 && link.batches {
            events = vec![json!({"kind":"batch","events":events})];
        }
        let mut last = Value::Null;
        for payload in events {
            self.input_ready(target, desktop)?;
            if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire)) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let mut request = self.request("ui.input", payload, 5)?;
            request.desktop_generation = desktop.generation;
            request.sign_in_desktop = target.view.sign_in;
            wire::send(&mut link.channel, &request).await?;
            let result = wire::reply(&mut link.channel, &request.id).await?;
            check_ack(&result)?;
            last = result;
        }
        self.input_ready(target, desktop)?;
        link.last_used = Instant::now();
        *holder = Some(link);
        Ok(last)
    }
}

impl Session {
    /// One local snapshot for the toolbar. Tools and interactive input are
    /// separate permissions. This never grants input or refreshes a picture.
    pub fn viewer_heartbeat(&self) -> io::Result<(Value, bool)> {
        let state = self.state();
        state.check()?;
        let desktop = state.desktop.borrow();
        Ok((desktop.report.clone(), desktop.permits_input()))
    }

    /// Late input replies belong to their original stream and desktop epoch.
    /// A target from a replaced view must not release the current viewer.
    pub fn current_input_view(&self, target: &InputTarget) -> bool {
        self.state().viewer.owns_input(target)
    }

    /// Single event from the focused user-facing viewer. The automation
    /// interface below never accepts a sign-in target, even for one key.
    pub fn send_viewer_event(&self, target: &InputTarget, event: InputEvent) -> io::Result<Value> {
        if target.is_sign_in()
            && matches!(
                event,
                InputEvent::Phone(_) | InputEvent::Pointer | InputEvent::PointerLeave
            )
        {
            return Err(denied());
        }
        self.submit_inputs(target, &[event])
    }

    pub fn send_inputs(&self, target: &InputTarget, events: &[InputEvent]) -> io::Result<Value> {
        if target.is_sign_in()
            || events
                .iter()
                .any(|e| matches!(e, InputEvent::SecureAttention | InputEvent::KeepAlive))
        {
            return Err(denied());
        }
        self.submit_inputs(target, events)
    }

    fn submit_inputs(&self, target: &InputTarget, events: &[InputEvent]) -> io::Result<Value> {
        if !(1..=16).contains(&events.len()) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let state = self.state();
        let desktop = state.desktop.borrow().clone();
        state.input_ready(target, &desktop)?;
        let payloads = events
            .iter()
            .map(|event| target.payload(*event, desktop.android))
            .collect::<io::Result<_>>()?;
        self.submit_payloads(target, &desktop, payloads, None)
    }

    fn submit_payloads(
        &self,
        target: &InputTarget,
        desktop: &Desktop,
        payloads: Vec<Value>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<Value> {
        let state = self.state();
        let mut revision = state.viewer.active.subscribe();
        self.runtime.block_on(async{
            tokio::select!{
                biased;
                _=revision.changed()=>Err(io::ErrorKind::Interrupted.into()),
                e=state.lost(desktop)=>Err(e),
                out=timeout(Duration::from_secs(5),state.dispatch_input(target,desktop,payloads,cancel))=>out.map_err(expired)?,
            }
        })
    }

    /// Synchronously invalidate queued input when the viewer loses focus.
    /// Closing the existing grant-bound socket invokes the receiver's release.
    pub fn release_input(&self) {
        self.state().viewer.invalidate(None, false, true);
    }

    /// Ask for one new capture when a visible Windows viewer regains focus.
    /// A refresh reply never restores input. Only observe() on a real image can.
    pub fn refresh_released_picture(&self) -> bool {
        let state = &self.lease.state;
        if state.viewer.active.borrow().release == FocusRelease::None
            || state.require_owner().is_err()
        {
            return false;
        }
        let desktop = state.desktop.borrow().clone();
        if !desktop.permits_input() || (!desktop.sign_in && desktop.require_tools().is_err()) {
            return false;
        }
        let mut view = state.viewer.active.subscribe();
        if state.viewer.active.send_if_modified(|v| {
            if v.release != FocusRelease::Released || v.live || v.stream.is_nil() {
                return false;
            }
            v.release = FocusRelease::RefreshRequested;
            true
        }) && view.borrow_and_update().release == FocusRelease::RefreshRequested
        {
            let state = state.clone();
            self.runtime.spawn(async move {
                tokio::select! {
                    biased;
                    _ = view.changed() => (),
                    _ = state.request_sample(&desktop) => (),
                }
            });
        }
        state.viewer.active.borrow().release != FocusRelease::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_negative_acknowledgement_is_recorded_as_declined() {
        let error = check_ack(&json!({"sent":true,"applied":false})).unwrap_err();
        assert!(input_declined(&error));
        assert_eq!(error.kind(), denied().kind());
        assert_eq!(error.to_string(), denied().to_string());
        assert!(!input_declined(&check_ack(&json!({})).unwrap_err()));
        assert!(check_ack(&json!({"sent":true})).is_ok());
    }

    #[test]
    fn service_sign_in_is_limited_to_the_current_viewer_and_matching_desktop() {
        let binary = "A".repeat(64);
        let mut d = Desktop::parse(
            json!({"session":{"connected":true,"ready":true},
                   "desktopGeneration":4,"desktopReady":true,"signedOut":true,
                   "followDesktop":true,"screenShareOnly":true,"controllerBinarySha256":binary}),
            false,
            &binary,
        )
        .unwrap();
        assert!(d.permits_input() && d.require_tools().is_err());
        let view = View {
            stream: Uuid::new_v4(),
            sign_in: true,
            live: true,
            ..Default::default()
        };
        let viewer = Viewer::default();
        viewer.active.send_replace(view);
        assert!(viewer.stream_id().is_err());
        let mut target = InputTarget {
            view,
            desktop: 4,
            layout: Geometry::default(),
            displayed: Instant::now(),
        };
        let mut frame = Frame {
            control: "stream_idle".into(),
            desktop_generation: 4,
            signed_out: true,
            ..Default::default()
        };
        assert!(target.renew(&mut frame, view, &d));
        frame.signed_out = false;
        assert!(!target.renew(&mut frame, view, &d));
        frame.signed_out = true;
        frame.transition = true;
        assert!(!target.renew(&mut frame, view, &d));
        let prior = d.clone();
        d.report["inputAllowed"] = false.into();
        viewer.observe(&prior, &d);
        assert!(!d.permits_input() && !viewer.owns_input(&target));
        d = prior;
        d.follows = false;
        assert!(!d.permits_input());
    }

    #[test]
    fn idle_preserves_only_the_current_live_capability() {
        let mut d = Desktop::parse(
            json!({"session":{"connected":true,"ready":true},
            "desktopGeneration":4,"desktopReady":true,"inputAllowed":true}),
            false,
            "",
        )
        .unwrap();
        let view = View {
            stream: Uuid::new_v4(),
            revision: 2,
            live: true,
            ..Default::default()
        };
        let mut picture = InputTarget {
            view,
            desktop: 4,
            layout: Geometry {
                width: 1280,
                height: 720,
                layout_id: "A".into(),
                ..Default::default()
            },
            displayed: Instant::now() - Duration::from_secs(2),
        };
        let mut idle = Frame {
            kind: 3,
            control: "stream_idle".into(),
            desktop_generation: 4,
            geometry: picture.layout.clone(),
            ..Default::default()
        };
        assert!(picture.renew(&mut idle, view, &d));
        assert!(idle.input_target.take().unwrap().displayed.elapsed() < Duration::from_secs(1));
        for release in [FocusRelease::Released, FocusRelease::RefreshRequested] {
            let released = View {
                revision: 3,
                live: false,
                release,
                ..view
            };
            assert!(picture.renew(&mut idle, released, &d));
            assert!(idle.input_target.is_none());
            assert!(!picture.renew(
                &mut idle,
                View {
                    revision: 4,
                    ..released
                },
                &d
            ));
        }
        assert!(!picture.renew(
            &mut idle,
            View {
                revision: 3,
                ..view
            },
            &d
        ));
        assert!(!picture.renew(
            &mut idle,
            View {
                stream: Uuid::new_v4(),
                ..view
            },
            &d
        ));
        idle.geometry.layout_id = "B".into();
        assert!(!picture.renew(&mut idle, view, &d));
        idle.geometry.layout_id = "A".into();
        d.generation = 5;
        assert!(!picture.renew(&mut idle, view, &d));
        d.generation = 4;
        d.sign_in = true;
        assert!(!picture.renew(&mut idle, view, &d));
        d.sign_in = false;
        d.report["inputAllowed"] = false.into();
        assert!(!picture.renew(&mut idle, view, &d));
        picture.view.live = false;
        assert!(picture.renew(&mut idle, picture.view, &d));
        assert!(idle.input_target.is_none());
        picture.displayed = Instant::now() - Duration::from_secs(3);
        assert!(!picture.renew(&mut idle, picture.view, &d));
    }
    #[test]
    fn bounded_interaction_requires_matching_layout_and_phone_approval() {
        let target = InputTarget {
            view: View::default(),
            desktop: 3,
            layout: Geometry {
                x: -1920,
                y: 0,
                width: 1920,
                height: 1080,
                layout_id: "left".into(),
            },
            displayed: Instant::now(),
        };
        let value = target
            .payload(
                InputEvent::Down {
                    x: -1919,
                    y: 2,
                    button: MouseButton::Right,
                },
                false,
            )
            .unwrap();
        assert_eq!(value["layoutId"], "left");
        assert_eq!(value["button"], "right");
        let typed = |key| InputEvent::Characters([key, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            target.payload(typed(0x00ea), false).unwrap(),
            json!({"kind":"text","text":"ê"})
        );
        assert!(target.payload(typed(0x00ea), true).is_err());
        for invalid in [0, 13, 0xd800] {
            assert!(target.payload(typed(invalid), false).is_err());
        }
        let nav = InputEvent::Phone(PhoneAction::QuickSettings);
        assert_eq!(
            target.payload(InputEvent::SecureAttention, false).unwrap(),
            json!({"kind":"secureAttention"})
        );
        assert_eq!(
            target.payload(InputEvent::KeepAlive, false).unwrap(),
            json!({"kind":"keepAlive"})
        );
        assert!(target.payload(InputEvent::SecureAttention, true).is_err());
        assert!(target.payload(InputEvent::KeepAlive, true).is_err());
        let mut locked = target.clone();
        locked.view.sign_in = true;
        assert!(locked.payload(InputEvent::SecureAttention, false).is_err());
        assert!(target.payload(nav, false).is_err());
        assert_eq!(
            target.payload(nav, true).unwrap(),
            json!({"kind":"system","action":"quick_settings"})
        );
        assert!(
            target
                .payload(InputEvent::Move { x: 0, y: 9 }, false)
                .is_err()
        );
        assert!(
            target
                .payload(
                    InputEvent::Key {
                        virtual_key: 255,
                        down: true,
                        extended: false
                    },
                    false
                )
                .is_err()
        );
        let mut d = Desktop::parse(
            json!({"platform":"android","session":{"connected":true,"ready":true}}),
            true,
            "",
        )
        .unwrap();
        assert!(!d.permits_input());
        d.report["inputAllowed"] = true.into();
        assert!(d.permits_input());
        d.sign_in = true;
        assert!(!d.permits_input());
    }
    #[test]
    fn only_a_current_signed_in_input_view_survives_the_handoff() {
        let desktop = |generation, signed_out, allowed| {
            Desktop::parse(
                json!({"session":{"connected":true,"ready":true},"desktopReady":true,
                       "desktopGeneration":generation,"screenShareOnly":true,
                       "signedOut":signed_out,"inputAllowed":allowed}),
                false,
                "",
            )
            .unwrap()
        };
        let first = desktop(1, false, true);
        let locked = desktop(2, true, true);
        let shared = desktop(3, false, true);
        assert!(!locked.permits_input());
        assert!(shared.permits_input() && shared.require_tools().is_err());
        assert!(!desktop(3, false, false).permits_input());

        let viewer = Viewer::default();
        let before = InputTarget {
            view: View {
                stream: Uuid::new_v4(),
                live: true,
                ..Default::default()
            },
            desktop: first.generation,
            layout: Geometry::default(),
            displayed: Instant::now(),
        };
        viewer.active.send_replace(before.view);
        assert!(viewer.owns_input(&before));
        viewer.observe(&first, &locked);
        viewer.observe(&locked, &shared);
        viewer
            .active
            .send_modify(|v| v.live = shared.permits_input());
        assert!(!viewer.owns_input(&before));
        let current = InputTarget {
            view: *viewer.active.borrow(),
            desktop: shared.generation,
            ..before
        };
        assert!(viewer.owns_input(&current));
    }

    #[test]
    fn focus_and_viewer_changes_revoke_queued_inputs() {
        let viewer = Viewer::default();
        let view = View {
            stream: Uuid::new_v4(),
            revision: 0,
            live: true,
            ..Default::default()
        };
        viewer.active.send_replace(view);
        viewer.invalidate(None, false, true);
        assert_eq!(viewer.active.borrow().release, FocusRelease::Released);
        assert!(viewer.stream_id().is_err());
        assert_ne!(*viewer.active.borrow(), view);
        viewer.reset(None, false);
        assert_eq!(viewer.active.borrow().release, FocusRelease::None);
        viewer.reset(Some(Uuid::new_v4()), true);
        assert_eq!(viewer.active.borrow().stream, view.stream);
        viewer.stop();
        assert!(viewer.active.borrow().stream.is_nil());
    }
}
