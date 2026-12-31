//! Questions and approved actions on a single authenticated viewer stream.
//! Closing the panel or crossing a desktop boundary drops the conversation.
use crate::{
    App, Event,
    diagnostics::{text_ctrl, text_steps, word_span},
    draw::*,
    model::{Action, Page, View},
    preferences::Language,
    window::text_fields::{Bar, Field, TextBox, Undo},
};
use rd_chat_provider::{Accounts, Error, Provider};
use std::{
    ptr,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};
use windows_sys::Win32::{
    Foundation::{HWND, SIZE},
    Graphics::{
        Gdi::{GetTextExtentExPointW, SelectObject},
        GdiPlus as gp,
    },
    UI::Input::KeyboardAndMouse::*,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelAction {
    Settings,
    Prompt,
    Send,
    Connect,
    Account(usize),
    Another,
    Usage,
    SignOut,
    Transcript,
    Mode(Mode),
    Approve(u64),
}
use PanelAction as A;
mod task;
use task::{Inspection, Mode, Proposal, Run, Sample, TaskError};

impl PanelAction {
    fn menu_item(self) -> bool {
        matches!(
            self,
            A::Another | A::Account(_) | A::Usage | A::SignOut | A::Mode(_)
        )
    }
}

fn next_focus(
    options: &[Action],
    current: Option<Action>,
    key: u16,
    shift: bool,
) -> Option<Action> {
    let last = options.len().checked_sub(1)?;
    let index = options.iter().position(|&a| Some(a) == current);
    let next = match key {
        VK_HOME => 0,
        VK_END => last,
        _ if key == VK_UP || key == VK_TAB && shift => {
            index.and_then(|i| i.checked_sub(1)).unwrap_or(last)
        }
        _ => index.map_or(0, |i| (i + 1) % options.len()),
    };
    Some(options[next])
}

#[derive(Default)]
struct Prompt {
    text: String,
    undo: Undo,
    caret_box: Rect,
    caret: usize,
    anchor: usize,
    high: Option<u16>,
    origin: i32,
    left: i32,
    stops: Vec<(i32, usize)>,
    dpi: u32,
}
impl Prompt {
    fn select(&mut self, position: usize, extend: bool) {
        self.caret = position;
        if !extend {
            self.anchor = position;
        }
    }
    fn range(&self) -> std::ops::Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }
    fn replace(&mut self, text: &str) {
        let range = self.range();
        let count = self.text[..range.start].encode_utf16().count()
            + self.text[range.end..].encode_utf16().count();
        let mut available = 4000usize.saturating_sub(count);
        let value: String = text
            .chars()
            .filter(|ch| !ch.is_control())
            .take_while(|ch| {
                if ch.len_utf16() > available {
                    return false;
                }
                available -= ch.len_utf16();
                true
            })
            .collect();
        let next = range.start + value.len();
        if range.is_empty() && value.is_empty() {
            return;
        }
        self.undo
            .remember(&self.text, self.caret, self.anchor, &value);
        self.text.replace_range(range, &value);
        self.stops.clear();
        self.select(next, false);
    }
    fn edit(&mut self, key: u16, ctrl: bool, shift: bool) {
        let (prev, next) = text_steps(&self.text, self.caret, self.anchor, ctrl, shift);
        match key {
            VK_HOME => self.select(0, shift),
            VK_END => self.select(self.text.len(), shift),
            VK_LEFT => self.select(prev, shift),
            VK_RIGHT => self.select(next, shift),
            VK_A if ctrl => {
                self.anchor = 0;
                self.select(self.text.len(), true);
            }
            VK_BACK | VK_DELETE => {
                if self.anchor == self.caret {
                    self.anchor = if key == VK_BACK { prev } else { next };
                }
                self.replace("");
            }
            _ => {}
        }
    }
    fn character(&mut self, unit: u16) {
        match unit {
            0xd800..=0xdbff => self.high = Some(unit),
            0xdc00..=0xdfff => {
                if let Some(high) = self.high.take()
                    && let Some(ch) = char::from_u32(
                        0x10000 + ((high as u32 - 0xd800) << 10) + unit as u32 - 0xdc00,
                    )
                {
                    self.replace(ch.encode_utf8(&mut [0; 4]));
                }
            }
            _ => {
                self.high = None;
                if let Some(ch) = char::from_u32(unit as u32)
                    && !ch.is_control()
                {
                    self.replace(ch.encode_utf8(&mut [0; 4]));
                }
            }
        }
    }
}

struct Message {
    text: String,
    user: bool,
    width: i32,
    height: i32,
    limit: i32,
    dpi: u32,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Work {
    Open,
    SignIn,
    SignOut,
    Ask,
}
struct Pending {
    ticket: Arc<AtomicBool>,
    work: Work,
}
impl Drop for Pending {
    fn drop(&mut self) {
        self.ticket.store(true, Ordering::Release);
    }
}
enum Outcome {
    Open(Result<Arc<Provider>, Error>),
    Account(Result<(), Error>),
    Answer(String, Result<String, TaskError>),
    Inspect(Inspection),
}
pub struct Reply {
    ticket: Arc<AtomicBool>,
    outcome: Outcome,
}

#[derive(Default)]
pub struct Chat {
    pub open: bool,
    provider: Option<Arc<Provider>>,
    accounts: Accounts,
    history: Vec<(String, String)>,
    transcript: Vec<Message>,
    prompt: Prompt,
    task: Option<Pending>,
    mode: Mode,
    allowed: bool,
    controlling: bool,
    proposal: Option<Proposal>,
    menu: bool,
    scroll: i32,
    bar: Bar,
    maximum: i32,
    transient: bool,
    desktop: i64,
    stream: u64,
}
impl Chat {
    pub(crate) fn scrollbar(&mut self, msg: u32, x: i32, y: i32, enabled: bool) -> bool {
        if let Some(pos) = self.bar.handle(msg, x, y, self.scroll, enabled) {
            self.scroll = pos;
            return true;
        }
        false
    }

    pub(crate) fn text_box(&mut self) -> Option<&mut dyn TextBox> {
        if self.open
            && !self.menu
            && self.accounts.signed_in
            && !self.pending(Work::SignIn)
            && !self.pending(Work::SignOut)
        {
            Some(&mut self.prompt)
        } else {
            None
        }
    }

    pub fn select_prompt(&mut self, x: i32, extend: bool, word: bool) -> bool {
        if !self.open
            || self.menu
            || !self.accounts.signed_in
            || self.pending(Work::SignIn)
            || self.pending(Work::SignOut)
        {
            return false;
        }
        self.prompt.click(x, extend, word);
        true
    }

    fn pending(&self, work: Work) -> bool {
        self.task.as_ref().is_some_and(|p| p.work == work)
    }
    // Expose the same button labels and selection a sighted user sees. Account
    // names, conversation text and the live image stay out of the MSAA model.
    pub(super) fn button_label(&self, a: A) -> &'static str {
        match a {
            A::Mode(mode) => mode.label(),
            A::Approve(_) => self.approval().map_or("ChatNext", |(_, key)| key),
            A::Send if self.pending(Work::Ask) => "ChatStop",
            A::Send => "ChatSend",
            A::Connect if self.pending(Work::SignIn) => "Cancel",
            A::Another if !self.accounts.labels.is_empty() => "ChatAccountOther",
            A::Connect | A::Another => "ChatConnect",
            A::Settings | A::Account(_) => "ChatAccountSettings",
            A::Prompt => "ChatPrompt",
            A::Transcript => "ChatGPT",
            A::Usage => "ChatUsage",
            A::SignOut => "ChatAccountSignOut",
        }
    }
    pub(super) fn menu_open(&self) -> bool {
        self.menu
    }
    pub(super) fn selected_account(&self, index: usize) -> bool {
        self.accounts.signed_in && self.accounts.selected == Some(index)
    }
    pub(super) fn busy(&self) -> bool {
        self.task.is_some()
    }
    fn stop_task(&mut self) {
        self.task = None;
        self.proposal = None;
        self.controlling = false;
    }
    fn cancel_question(&mut self, lang: Language) {
        self.stop_task();
        self.message(lang.text("ChatStopped").into(), false, false);
    }
    fn clear(&mut self) {
        self.stop_task();
        self.history.clear();
        self.transcript.clear();
        self.prompt = Prompt::default();
        self.menu = false;
        self.scroll = 0;
        self.bar = Bar::default();
        self.transient = false;
    }
    fn message(&mut self, text: String, user: bool, temporary: bool) {
        if self.transient {
            self.transcript.pop();
        }
        self.transient = temporary;
        if !user
            && self
                .transcript
                .last()
                .is_some_and(|last| !last.user && last.text == text)
        {
            return;
        }
        self.transcript.push(Message {
            text,
            user,
            width: 0,
            height: 0,
            limit: 0,
            dpi: 0,
        });
        if self.transcript.len() > 96 {
            self.transcript.remove(0);
        }
        self.scroll = i32::MAX;
    }
    fn focus(&self) -> Action {
        Action::ChatPanel(if self.accounts.signed_in {
            A::Prompt
        } else {
            A::Connect
        })
    }
    fn record(&mut self, question: String, answer: String) {
        self.history.push((question, answer.clone()));
        if self.history.len() > 3 {
            self.history.remove(0);
        }
        self.message(answer, false, false);
    }
}

impl App {
    fn chat_frame(&self) -> Option<&crate::playback::Picture> {
        let view = &self.view;
        if self.isolated
            || !view.can_control
            || !(view.viewer.tools || view.viewer.phone)
            || view.page != Page::Screen
            || !view.status.connected
            || view.status.ending
            || !view.status.streaming
            || view.status.preview
            || view.status.reconnecting
            || view.viewer.desktop_paused
            || self.local.hidden_since.is_some()
            || self.minimized
            || self.closing
        {
            return None;
        }
        let playback = self.playback.as_ref()?;
        if !playback.fresh() || playback.stop.load(Ordering::Acquire) {
            return None;
        }
        let hb = playback.session.latest_heartbeat().ok()?;
        let current = hb["desktopGeneration"].as_i64().unwrap_or_default();
        if !hb["desktopReady"].as_bool().unwrap_or(current == 0)
            || hb["signedOut"] == true
            || hb["screenShareOnly"] == true
            || hb["session"]["connected"] != true
            || current != view.viewer.desktop
        {
            return None;
        }
        playback
            .picture
            .as_ref()
            .filter(|p| p.generation == current && !p.signed_out && !p.transition)
    }
    fn start_chat_work(
        &mut self,
        work: Work,
        run: impl FnOnce(&Arc<AtomicBool>) -> Outcome + Send + 'static,
    ) {
        let ticket = Arc::new(AtomicBool::new(false));
        self.view.chat.task = Some(Pending {
            ticket: ticket.clone(),
            work,
        });
        let tx = self.tx.clone();
        let id = self.local.generation;
        thread::spawn(move || {
            let outcome = run(&ticket);
            if !ticket.load(Ordering::Acquire) {
                let _ = tx.send(Event::Chat(id, Reply { ticket, outcome }));
            }
        });
    }
    pub fn toggle_chat(&mut self) {
        if self.view.chat.open {
            self.close_chat();
            return;
        }
        let Some(picture) = self.chat_frame() else {
            return;
        };
        let desktop = picture.generation;
        let Some(playback) = &self.playback else {
            return;
        };
        self.view.chat = Chat {
            open: true,
            desktop,
            stream: playback.epoch,
            mode: Mode::load(&self.view.root),
            ..Chat::default()
        };
        self.view.focus = None;
        let root = self.view.root.clone();
        self.start_chat_work(Work::Open, move |_| {
            Outcome::Open(Provider::open(&root).map(Arc::new))
        });
        self.dirty = true;
    }
    pub fn close_chat(&mut self) {
        if self.view.chat.open {
            self.view.chat = Chat::default();
            if matches!(self.view.focus, Some(Action::ChatPanel(_))) {
                self.view.focus = None;
            }
            self.dirty = true;
        }
    }
    pub(crate) fn cancel_chat_control(&mut self) {
        if self.view.chat.controlling {
            self.view.chat.cancel_question(self.view.language);
            self.dirty = true;
        }
    }

    pub fn chat_tick(&mut self) {
        if !self.view.chat.open {
            return;
        }
        let allowed = self.chat_can_control();
        if self.view.chat.allowed != allowed {
            self.view.chat.allowed = allowed;
            self.dirty = true;
        }
        if self.view.page != Page::Screen
            || !(self.view.viewer.tools || self.view.viewer.phone)
            || !self.view.can_control
            || self.view.status.ending
            || !self.view.status.connected
            || self.view.chat.desktop != self.view.viewer.desktop
            || self.local.hidden_since.is_some()
            || self.playback.as_ref().is_none_or(|p| {
                p.epoch != self.view.chat.stream
                    || p.picture.as_ref().is_some_and(|pic| {
                        pic.transition || pic.signed_out || pic.generation != self.view.chat.desktop
                    })
            })
        {
            self.close_chat();
        } else if self.view.chat.pending(Work::Ask)
            && (self.chat_frame().is_none() || self.view.chat.controlling && !allowed)
        {
            self.view.chat.cancel_question(self.view.language);
            self.dirty = true;
        }
    }
    fn chat_account(&mut self, index: Option<usize>) {
        let Some(provider) = self.view.chat.provider.clone() else {
            return;
        };
        let lang = self.view.language;
        self.view.chat.clear();
        self.view
            .chat
            .message(lang.text("ChatAccountWaiting").into(), false, true);
        self.start_chat_work(Work::SignIn, move |cancel| {
            Outcome::Account(provider.sign_in(index, lang.text("ChatReturn"), cancel))
        });
        self.view.focus = Some(Action::ChatPanel(A::Connect));
    }
    fn send_question(&mut self) {
        let chat = &self.view.chat;
        if chat.task.is_some() || !chat.accounts.signed_in {
            return;
        }
        let Some(provider) = chat.provider.clone() else {
            return;
        };
        let text = chat.prompt.text.trim().to_owned();
        if text.is_empty() {
            return;
        }
        let Some(picture) = self.chat_frame() else {
            self.view
                .chat
                .message(self.view.language.text("ChatNoScreen").into(), false, false);
            return;
        };
        if picture.generation != chat.desktop
            || self
                .playback
                .as_ref()
                .is_none_or(|p| p.epoch != chat.stream)
        {
            self.close_chat();
            return;
        }
        let sample = Sample::from(picture);
        let mode = if self.chat_can_control() {
            chat.mode
        } else {
            Mode::View
        };
        let session = self.playback.as_ref().unwrap().session.clone();
        let tx = self.tx.clone();
        let generation = self.local.generation;
        let previous = chat.history.clone();
        let phone = self.view.viewer.phone;
        let chat = &mut self.view.chat;
        chat.controlling = mode != Mode::View;
        chat.prompt = Prompt::default();
        chat.message(text.clone(), true, false);
        chat.message(self.view.language.text("ChatLooking").into(), false, true);
        self.start_chat_work(Work::Ask, move |cancel| {
            let run = Run {
                tx,
                generation,
                mode,
                session,
                phone,
                ticket: cancel.clone(),
            };
            let result = run.answer(&provider, &text, &previous, sample);
            Outcome::Answer(text, result)
        });
    }
    pub fn chat_action(&mut self, action: A) {
        self.chat_tick();
        if !self.view.chat.open || self.view.modal || self.isolated {
            return;
        }
        self.dirty = true;
        let lang = self.view.language;
        let chat = &mut self.view.chat;
        let menu = chat.menu;
        chat.menu = false;
        self.view.focus = Some(chat.focus());
        match action {
            A::Settings if !chat.pending(Work::SignIn) && !chat.pending(Work::SignOut) => {
                chat.menu = !menu
            }
            A::Mode(mode) if menu && chat.allowed && mode != chat.mode => {
                if chat.pending(Work::Ask) {
                    chat.cancel_question(lang);
                }
                if mode.save(&self.view.root).is_ok() {
                    chat.mode = mode;
                } else {
                    chat.message(lang.text("ChatModeSaveFailed").into(), false, false);
                }
            }
            A::Approve(id) if !menu && chat.controlling && chat.allowed => chat.approve(id),
            A::Send if chat.pending(Work::Ask) => chat.cancel_question(lang),
            A::Connect if chat.pending(Work::SignIn) => {
                chat.clear();
                if !chat.accounts.signed_in {
                    chat.message(lang.text("ChatAccountSharing").into(), false, false);
                }
                self.view.focus = Some(chat.focus());
            }
            A::Send => self.send_question(),
            A::Connect if chat.task.is_none() && !chat.accounts.signed_in => {
                let selected = chat.accounts.selected;
                self.chat_account(selected);
            }
            A::Account(i) if menu && i < chat.accounts.labels.len() => self.chat_account(Some(i)),
            A::Another if menu => self.chat_account(None),
            A::SignOut if menu && chat.accounts.can_sign_out => {
                let Some(provider) = chat.provider.clone() else {
                    return;
                };
                chat.clear();
                self.start_chat_work(Work::SignOut, move |_| {
                    Outcome::Account(provider.sign_out())
                });
            }
            A::Usage if menu => match rd_chat_provider::open_usage() {
                Ok(()) => {}
                Err(_) => chat.message(lang.text("ChatUnavailable").into(), false, false),
            },
            _ => {}
        }
    }
    pub fn chat_reply(&mut self, reply: Reply) {
        self.chat_tick();
        let chat = &mut self.view.chat;
        if !chat.open
            || !chat
                .task
                .as_ref()
                .is_some_and(|task| Arc::ptr_eq(&task.ticket, &reply.ticket))
        {
            return;
        }
        let lang = self.view.language;
        if let Outcome::Inspect(inspection) = reply.outcome {
            self.inspect_chat(inspection);
            return;
        }
        let work = chat.task.take().unwrap().work;
        chat.stop_task();
        if let Outcome::Open(Ok(ref provider)) = reply.outcome {
            chat.provider = Some(provider.clone());
        }
        chat.accounts = chat
            .provider
            .as_ref()
            .map(|p| p.accounts())
            .unwrap_or_default();
        match reply.outcome {
            Outcome::Open(Err(_)) => {
                chat.message(lang.text("ChatAccountFailed").into(), false, false)
            }
            Outcome::Open(Ok(_)) if !chat.accounts.signed_in => {
                chat.message(lang.text("ChatAccountSharing").into(), false, false)
            }
            Outcome::Account(result) => {
                chat.clear();
                if !chat.accounts.signed_in {
                    chat.message(lang.text("ChatAccountSharing").into(), false, false);
                }
                if let Err(error) = result {
                    let key = match error {
                        Error::Restricted => "ChatDenied",
                        _ if work == Work::SignOut && !chat.accounts.signed_in => {
                            "ChatAccountRevokeFailed"
                        }
                        _ => "ChatAccountFailed",
                    };
                    chat.message(lang.text(key).into(), false, false);
                } else if work == Work::SignIn {
                    chat.message(
                        format!(
                            "{}.\n\n{}",
                            lang.text("ChatAccountWelcome"),
                            lang.text("ChatAccountPlan")
                        ),
                        false,
                        true,
                    );
                }
            }
            Outcome::Answer(question, Ok(answer)) => chat.record(question, answer),
            Outcome::Answer(_, Err(error)) => {
                if !chat.accounts.signed_in {
                    chat.clear();
                }
                let key = match error {
                    TaskError::NoScreen => "ChatNoScreen",
                    TaskError::Unconfirmed => "ChatUnconfirmed",
                    TaskError::Provider(error) => match error {
                        Error::SignIn => "ChatSignAgain",
                        Error::Restricted => "ChatDenied",
                        Error::Limit => "ChatLimit",
                        Error::InvalidReply => "ChatInvalid",
                        Error::Unsupported => "ChatUnsupported",
                        Error::Cancelled => "ChatStopped",
                        Error::Unavailable => "ChatUnavailable",
                    },
                };
                chat.message(lang.text(key).into(), false, false);
            }
            _ => {}
        }
        self.view.focus = Some(chat.focus());
        self.dirty = true;
    }
    pub fn chat_scroll(&mut self, delta: i32) {
        let chat = &mut self.view.chat;
        if !chat.open || self.view.modal {
            return;
        }
        chat.scroll = chat
            .scroll
            .saturating_sub(delta * 54)
            .clamp(0, chat.maximum);
        self.dirty = true;
    }
    pub fn chat_char(&mut self, unit: u16) -> bool {
        let chat = &mut self.view.chat;
        if !chat.open || self.view.modal {
            return false;
        }
        if !chat.menu
            && chat.accounts.signed_in
            && !chat.pending(Work::SignIn)
            && !chat.pending(Work::SignOut)
            && self.view.focus == Some(Action::ChatPanel(A::Prompt))
            && !text_ctrl()
        {
            chat.prompt.character(unit);
            self.dirty = true;
        }
        true
    }
    pub fn chat_key(&mut self, key: u16) -> bool {
        if !self.view.chat.open || self.view.modal {
            return false;
        }
        self.dirty = true;
        let ctrl = text_ctrl();
        let shift = unsafe { GetKeyState(VK_SHIFT as i32) } < 0;
        let chat = &mut self.view.chat;
        if key == VK_ESCAPE {
            if chat.menu {
                chat.menu = false;
                self.view.focus = Some(chat.focus());
            } else {
                self.close_chat();
            }
            return true;
        }
        if key == VK_TAB || (chat.menu && matches!(key, VK_DOWN | VK_UP | VK_HOME | VK_END)) {
            let options = self
                .view
                .areas
                .iter()
                .filter_map(|&(_, a)| match a {
                    Action::ChatPanel(A::Transcript) => None,
                    Action::ChatPanel(item) if item.menu_item() == chat.menu => Some(a),
                    _ => None,
                })
                .collect::<Vec<_>>();
            self.view.focus = next_focus(&options, self.view.focus, key, shift);
            return true;
        }
        let focus = match self.view.focus {
            Some(Action::ChatPanel(a)) if a.menu_item() == chat.menu => Some(a),
            _ => None,
        };
        if key == VK_RETURN || key == VK_SPACE && focus != Some(A::Prompt) {
            if !chat.menu && focus == Some(A::Prompt) {
                self.send_question();
            } else if let Some(a) = focus {
                self.chat_action(a);
            }
            return true;
        }
        if matches!(key, VK_PRIOR | VK_NEXT) {
            let page = chat.bar.page;
            chat.scroll = chat
                .scroll
                .saturating_add(if key == VK_PRIOR { -page } else { page })
                .clamp(0, chat.maximum);
            return true;
        }
        if focus == Some(A::Prompt)
            && let Some(prompt) = chat.text_box()
        {
            prompt.shortcut(self.hwnd, key, ctrl, shift, false);
        }
        true
    }
}

impl TextBox for Prompt {
    fn field(&self) -> Field {
        Field {
            caret: self.caret_box,
            undo: self.undo.available(),
            selected: self.range().len(),
            length: self.text.len(),
        }
    }
    fn shortcut(&mut self, hwnd: HWND, key: u16, ctrl: bool, shift: bool, _: bool) -> bool {
        let (key, ctrl, shift) = crate::window::text_fields::edit_chord(key, ctrl, shift);
        match key {
            VK_Z if ctrl => {
                self.undo
                    .swap(&mut self.text, &mut self.caret, &mut self.anchor);
                self.stops.clear();
                self.high = None;
            }
            VK_C | VK_X if ctrl => {
                let text = &self.text[self.range()];
                if !text.is_empty()
                    && crate::clipboard::write_text(hwnd, text).is_ok()
                    && key == VK_X
                {
                    self.replace("");
                }
            }
            VK_V if ctrl => {
                if let Ok(value) = crate::clipboard::read_text(hwnd) {
                    self.replace(&value.replace("\r\n", " ").replace(['\r', '\n'], " "));
                }
            }
            _ => self.edit(key, ctrl, shift),
        }
        true
    }
}

impl Prompt {
    fn click(&mut self, x: i32, extend: bool, word: bool) {
        let x = x - self.origin;
        let i = self.stops.partition_point(|&(edge, _)| edge < x);
        let at = match self.stops.get(i) {
            Some(&(edge, _)) if i > 0 && x - self.stops[i - 1].0 < edge - x => self.stops[i - 1].1,
            Some(&(_, at)) => at,
            None => self.text.len(),
        };
        if word {
            let span = word_span(&self.text, at);
            self.anchor = span.start;
            self.select(span.end, true);
        } else {
            self.select(at, extend);
        }
    }

    fn measure_stops(&mut self, c: &Canvas) {
        if self.dpi == c.dpi && !self.stops.is_empty() {
            return;
        }
        self.stops.clear();
        self.stops.push((0, 0));
        self.dpi = c.dpi;
        if self.text.is_empty() {
            return;
        }
        let units: Vec<_> = self.text.encode_utf16().collect();
        let mut widths = vec![0; units.len()];
        // GDI returns one cumulative advance per UTF-16 code unit. Only
        // complete Unicode scalars become selectable UTF-8 byte positions.
        let measured = unsafe {
            let old = SelectObject(c.dc, c.font(17, false));
            let ok = GetTextExtentExPointW(
                c.dc,
                units.as_ptr(),
                units.len() as i32,
                i32::MAX,
                ptr::null_mut(),
                widths.as_mut_ptr(),
                &mut SIZE::default(),
            );
            SelectObject(c.dc, old);
            ok != 0
        };
        if measured {
            let mut end = 0;
            for (at, ch) in self.text.char_indices() {
                end += ch.len_utf16();
                let edge = (widths[end - 1] * 96 + c.dpi as i32 - 1) / c.dpi as i32;
                self.stops.push((edge, at + ch.len_utf8()));
            }
        }
    }

    fn draw(&mut self, c: &Canvas, b: Rect, focused: bool, lang: Language) {
        self.measure_stops(c);
        let p = c.colors;
        if self.text.is_empty() {
            let label = lang.text("ChatPrompt");
            let size = if c.measure(label, 17, false, 0).0 > b.2 {
                13
            } else {
                17
            };
            c.text(
                b,
                label,
                size,
                false,
                if p.dark { 0xc1c1c1 } else { 0x6d6d6d },
                LEFT,
            );
        }
        let save = c.clip(b);
        let offset = |n: usize| {
            if n == 0 {
                0
            } else {
                c.measure(&self.text[..n], 17, false, 0).0
            }
        };
        let caret = offset(self.caret);
        // Keep the text stationary when clicking inside a scrolled composer.
        // Only move the viewport when the caret reaches one of its edges.
        let last = self.stops.last().map_or(0, |&(edge, _)| edge).max(caret);
        self.left = self
            .left
            .min((last + 2 - b.2).max(0))
            .min(caret)
            .max((caret + 2 - b.2).max(0));
        let x = b.0 - self.left;
        self.origin = x;
        self.caret_box = Rect(x + caret, b.1 + 2, 1, b.3 - 4);
        if focused {
            let range = self.range();
            if range.is_empty() {
                c.fill(self.caret_box, p.text);
            } else {
                let from = offset(range.start);
                c.fill(
                    Rect(x + from, b.1 + 1, offset(range.end) - from, b.3 - 2),
                    if p.dark { 0x345367 } else { 0xb3d9fc },
                );
            }
        }
        c.text(
            Rect(x, b.1, 128000, b.3),
            &self.text,
            17,
            false,
            p.text,
            LEFT,
        );
        c.unclip(save);
    }
}

fn panel_width(width: i32) -> i32 {
    (width / 3).clamp(286, 358).min((width - 1).max(0))
}
impl View {
    /// Reserve viewer space before playback draws. The reduced bounds also
    /// drive zoom and user-driven coordinate mapping.
    pub fn split_chat(&mut self, c: &Canvas, area: Rect) -> Rect {
        if !self.chat.open {
            return area;
        }
        let w = panel_width(area.2);
        if w < 100 || area.3 < 132 {
            return area;
        }
        let (x, y, h) = (area.0 + area.2 - w, area.1, area.3);
        let lang = self.language;
        let p = c.colors;
        let fg = if p.dark { p.text } else { 0x172833 };
        let panel = Rect(x, y, w, h);
        let save = c.clip(panel);
        c.fill(panel, p.surface);
        c.fill(Rect(x, y, 1, h), if p.dark { p.border } else { 0xd3d8dc });
        c.text(
            Rect(x + 12, y + 7, w - 24, 25),
            "ChatGPT",
            18,
            true,
            fg,
            LEFT,
        );
        let composer = Rect(x + 58, y + h - 70, w - 73, 48);
        let settings = Rect(x + 8, composer.1 + 3, 42, 42);
        let send = Rect(x + w - 57, composer.1 + 8, 32, 32);
        let approval = self.chat.approval();
        let messages = Rect(
            x + 1,
            y + 49,
            w - 1,
            (h - 131 - if approval.is_some() { 51 } else { 0 }).max(1),
        );
        self.areas
            .push((messages, Action::ChatPanel(A::Transcript)));
        let chat = &mut self.chat;
        let waiting = chat.pending(Work::SignIn);
        let loading = chat.pending(Work::Open) || chat.pending(Work::SignOut);
        let connected = chat.accounts.signed_in && !waiting && !loading;
        let clip = c.clip(messages);
        let limit = messages.2 - 32;
        let mut total = 0i32;
        for msg in &mut chat.transcript {
            let max = if msg.user { limit * 3 / 4 } else { limit };
            if msg.limit != max || msg.dpi != c.dpi {
                let (pad, vertical) = if msg.user { (24, 15) } else { (0, 0) };
                let (mw, mh) = c.measure(&msg.text, 17, false, (max - pad).max(1));
                msg.width = (mw + pad + 2).min(max);
                msg.height = mh.max(20) + vertical;
                msg.limit = max;
                msg.dpi = c.dpi;
            }
            total = total.saturating_add(msg.height + if msg.user { 17 } else { 13 });
        }
        chat.maximum = (total - messages.3).max(0);
        // ScrollControlIntoView keeps the beginning of an oversized new
        // answer visible instead of skipping straight to its last line.
        if chat.scroll == i32::MAX
            && let Some(last) = chat.transcript.last()
        {
            chat.scroll = total - last.height - if last.user { 17 } else { 13 };
        }
        chat.scroll = chat.scroll.clamp(0, chat.maximum);
        let mut row = messages.1 - chat.scroll;
        for msg in &chat.transcript {
            let left = if msg.user {
                messages.0 + 16 + limit - msg.width
            } else {
                messages.0 + 16
            };
            let mut item = Rect(left, row, msg.width, msg.height);
            if row + msg.height >= messages.1 && row < messages.1 + messages.3 {
                if msg.user {
                    c.round(item, 14., if p.dark { 0x3a5069 } else { 0xdbecfc }, None);
                    item = item.inset(12, 7);
                }
                c.text(item, &msg.text, 17, false, fg, WRAP);
            }
            row += msg.height + if msg.user { 17 } else { 13 };
        }
        let thumb = chat.bar.layout(
            Rect(x + w - 12, messages.1, 12, messages.3),
            false,
            chat.maximum,
            messages.3,
            chat.scroll,
            12,
        );
        if chat.maximum > 0 {
            c.fill(Rect(x + w - 8, thumb.1, 5, thumb.3), p.border);
        }
        c.unclip(clip);
        if let Some((id, key)) = approval {
            let button = Rect(x + 16, composer.1 - 51, w - 32, 38);
            c.round(button, 6., p.surface, Some(TEAL));
            c.text(button.inset(4, 0), lang.text(key), 14, false, fg, CENTER);
            self.areas.push((button, Action::ChatPanel(A::Approve(id))));
        }
        logo(c, settings, if waiting { p.muted } else { fg });
        if !waiting && !loading && chat.provider.is_some() {
            self.areas.push((settings, Action::ChatPanel(A::Settings)));
        }
        if connected {
            c.round(
                composer,
                24.,
                p.surface,
                Some(if p.dark { 0xa1a1a1 } else { 0x808c99 }),
            );
            let prompt = Rect(
                composer.0 + 18,
                composer.1 + 12,
                (send.0 - composer.0 - 22).max(1),
                24,
            );
            chat.prompt.draw(
                c,
                prompt,
                self.focus == Some(Action::ChatPanel(A::Prompt)),
                lang,
            );
            self.areas.push((composer, Action::ChatPanel(A::Prompt)));
            self.areas.push((send, Action::ChatPanel(A::Send)));
            c.dot(send, 0xb0ddff);
            if chat.pending(Work::Ask) {
                c.fill(Rect(send.0 + 10, send.1 + 10, 12, 12), 0);
            } else {
                let arrow = Shape::new(c, send.0, send.1, 1., 0, 2.2);
                arrow.line(16., 9., 16., 24.);
                arrow.chain(&[(9, 15), (16, 8), (23, 15)]);
            }
        } else {
            let enabled = !loading && chat.provider.is_some();
            if enabled {
                self.areas.push((composer, Action::ChatPanel(A::Connect)));
            }
            c.round(
                composer,
                6.,
                p.surface,
                Some(if enabled { TEAL } else { p.border }),
            );
            c.text(
                composer.inset(4, 0),
                lang.text(if waiting { "Cancel" } else { "ChatConnect" }),
                14,
                false,
                if enabled { fg } else { p.muted },
                CENTER,
            );
        }
        if chat.menu {
            let mut items = Vec::new();
            for (i, label) in chat.accounts.labels.iter().enumerate() {
                items.push((
                    label.as_str(),
                    Some(A::Account(i)),
                    chat.accounts.signed_in && chat.accounts.selected == Some(i),
                ));
            }
            items.push((
                lang.text(if chat.accounts.labels.is_empty() {
                    "ChatConnect"
                } else {
                    "ChatAccountOther"
                }),
                Some(A::Another),
                false,
            ));
            items.push(("", None, false));
            for mode in [Mode::View, Mode::Ask, Mode::Auto] {
                items.push((
                    lang.text(mode.label()),
                    chat.allowed.then_some(A::Mode(mode)),
                    chat.selected_mode(mode),
                ));
            }
            if !chat.allowed {
                items.push((lang.text("ChatViewLocked"), None, false));
            }
            items.extend([
                ("", None, false),
                (lang.text("ChatUsage"), Some(A::Usage), false),
            ]);
            if chat.accounts.can_sign_out {
                items.push((lang.text("ChatAccountSignOut"), Some(A::SignOut), false));
            }
            let height = items
                .iter()
                .map(|(text, _, _)| if text.is_empty() { 7 } else { 25 })
                .sum::<i32>()
                + 4;
            let menu = Rect(x + 8, (settings.1 - height).max(y + 1), w - 16, height);
            c.fill(menu, p.border);
            c.fill(menu.inset(1, 1), p.surface);
            self.areas.push((menu, Action::ChatPanel(A::Transcript)));
            let mut row = menu.1 + 2;
            for (text, action, selected) in items {
                if text.is_empty() {
                    c.fill(Rect(menu.0 + 6, row + 3, menu.2 - 12, 1), p.border);
                    row += 7;
                    continue;
                }
                let r = Rect(menu.0 + 2, row, menu.2 - 4, 25);
                if let Some(item) = action {
                    let choice = Action::ChatPanel(item);
                    if self.pointer == Some(choice) || self.focus == Some(choice) {
                        c.fill(r, if p.dark { p.selected } else { 0xe0f3ff });
                    }
                    self.areas.push((r, choice));
                }
                if selected {
                    c.text(Rect(r.0, row, 24, 25), "✓", 14, false, p.text, CENTER);
                }
                c.text(
                    Rect(r.0 + 26, row, r.2 - 30, 25),
                    text,
                    14,
                    false,
                    if action.is_some() || selected {
                        p.text
                    } else {
                        p.muted
                    },
                    LEFT,
                );
                row += 25;
            }
        }
        c.unclip(save);
        Rect(area.0, area.1, area.2 - w, area.3)
    }
}

// Reuse the same bundled official vector as ChatGptPanel. The asset only
// contains absolute M/L/V/C/Z commands in its 21-unit viewport.
enum Stroke {
    Start,
    Line([f32; 4]),
    Curve([f32; 8]),
    Close,
}
fn logo_path() -> Option<Vec<Stroke>> {
    const ASSET: &str = include_str!("../../../../mobile/app/src/main/res/drawable/ic_chatgpt.xml");
    let path = ASSET
        .split_once("android:pathData=\"")?
        .1
        .split_once('"')?
        .0;
    let mut starts = path
        .match_indices(|ch: char| ch.is_ascii_alphabetic())
        .peekable();
    let mut output = vec![];
    let mut point = (0., 0.);
    while let Some((i, command)) = starts.next() {
        let next = starts.peek().map_or(path.len(), |(n, _)| *n);
        let values = path[i + 1..next]
            .split_ascii_whitespace()
            .map(str::parse::<f32>)
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        let (x, y) = point;
        match (command, values.as_slice()) {
            ("M", &[a, b]) => {
                point = (a, b);
                output.push(Stroke::Start);
            }
            ("L", &[a, b]) => {
                point = (a, b);
                output.push(Stroke::Line([x, y, a, b]));
            }
            ("V", &[b]) => {
                point = (x, b);
                output.push(Stroke::Line([x, y, x, b]));
            }
            ("C", &[a, b, c, d, e, f]) => {
                point = (e, f);
                output.push(Stroke::Curve([x, y, a, b, c, d, e, f]));
            }
            ("Z", []) => output.push(Stroke::Close),
            _ => return None,
        }
    }
    Some(output)
}
fn logo(c: &Canvas, b: Rect, color: Color) {
    static PATH: OnceLock<Vec<Stroke>> = OnceLock::new();
    let points = PATH.get_or_init(|| logo_path().unwrap_or_default());
    let mut graphics = ptr::null_mut();
    let mut path = ptr::null_mut();
    let mut brush = ptr::null_mut();
    // SAFETY: the UI owns this memory DC during paint. GDI+ borrows it only
    // while drawing this one vector and all objects are released locally.
    unsafe {
        if gp::GdipCreateFromHDC(c.dc, &mut graphics) != gp::Ok {
            return;
        }
        if gp::GdipCreatePath(gp::FillModeWinding, &mut path) == gp::Ok {
            let unit = b.2.min(b.3) as f32 * c.dpi as f32 / (96. * 21.);
            gp::GdipSetSmoothingMode(graphics, gp::SmoothingModeAntiAlias);
            gp::GdipTranslateWorldTransform(
                graphics,
                c.scale(b.0) as f32,
                c.scale(b.1) as f32,
                gp::MatrixOrderPrepend,
            );
            gp::GdipScaleWorldTransform(graphics, unit, unit, gp::MatrixOrderPrepend);
            for stroke in points {
                match *stroke {
                    Stroke::Start => gp::GdipStartPathFigure(path),
                    Stroke::Line([x, y, a, b]) => gp::GdipAddPathLine(path, x, y, a, b),
                    Stroke::Curve([x, y, a, b, c, d, e, f]) => {
                        gp::GdipAddPathBezier(path, x, y, a, b, c, d, e, f)
                    }
                    Stroke::Close => gp::GdipClosePathFigure(path),
                };
            }
            if gp::GdipCreateSolidFill(0xff000000 | color, &mut brush) == gp::Ok {
                gp::GdipFillPath(graphics, brush.cast(), path);
                gp::GdipDeleteBrush(brush.cast());
            }
            gp::GdipDeletePath(path);
        }
        gp::GdipDeleteGraphics(graphics);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_navigation_stays_in_enabled_items_and_wraps() {
        let items = [A::Another, A::Usage, A::SignOut].map(Action::ChatPanel);
        assert!(!A::Connect.menu_item() && !A::Prompt.menu_item());
        assert_eq!(
            next_focus(&items, Some(items[1]), VK_HOME, false),
            Some(items[0])
        );
        assert_eq!(next_focus(&items, None, VK_END, false), Some(items[2]));
        assert_eq!(
            next_focus(&items, Some(items[0]), VK_UP, false),
            Some(items[2])
        );
        assert_eq!(
            next_focus(&items, Some(items[2]), VK_DOWN, false),
            Some(items[0])
        );
        assert_eq!(next_focus(&[], None, VK_TAB, true), None);
    }
    #[test]
    fn original_asset_and_panel_size_are_preserved() {
        let path = logo_path().expect("bundled ChatGPT vector");
        assert_eq!(
            path.iter().filter(|s| matches!(s, Stroke::Close)).count(),
            8
        );
        assert_eq!(
            path.iter()
                .filter(|s| matches!(s, Stroke::Curve(_)))
                .count(),
            72
        );
        assert_eq!(
            [panel_width(800), panel_width(960), panel_width(1300)],
            [286, 320, 358]
        );
    }

    #[test]
    fn composer_preserves_utf16_limit_and_clears_its_local_selection() {
        let mut prompt = Prompt::default();
        prompt.replace(&"a".repeat(3998));
        for unit in "🙂!".encode_utf16() {
            prompt.character(unit);
        }
        assert_eq!(prompt.text.encode_utf16().count(), 4000);
        assert!(prompt.text.ends_with('🙂'));
        prompt.edit(VK_BACK, false, false);
        assert_eq!(prompt.text.len(), 3998);
        prompt.edit(VK_A, true, false);
        prompt.replace("fixture");
        assert_eq!(prompt.text, "fixture");
        prompt.replace(" été 🙂");
        prompt.edit(VK_LEFT, true, true);
        assert_eq!(&prompt.text[prompt.range()], "🙂");
        prompt.edit(VK_RIGHT, false, false);
        assert_eq!(prompt.caret, prompt.text.len());
        prompt.edit(VK_BACK, true, false);
        assert_eq!(prompt.text, "fixture été ");
    }

    #[test]
    fn a_single_undo_reverses_adjacent_unicode_typing() {
        let mut prompt = Prompt::default();
        for unit in "日本語 🙂".encode_utf16() {
            prompt.character(unit);
        }
        assert_eq!(prompt.text, "日本語 🙂");
        prompt.shortcut(ptr::null_mut(), VK_Z, true, false, false);
        assert!(prompt.text.is_empty());
        prompt.shortcut(ptr::null_mut(), VK_Z, true, false, false);
        assert_eq!(prompt.text, "日本語 🙂");
        assert_eq!(prompt.caret, prompt.text.len());
    }

    #[test]
    fn proportional_prompt_click_drag_and_double_click_stay_on_character_boundaries() {
        use windows_sys::Win32::Graphics::Gdi::{CreateCompatibleDC, DeleteDC};
        let dc = unsafe { CreateCompatibleDC(ptr::null_mut()) };
        assert!(!dc.is_null());
        let mut prompt = Prompt {
            origin: 27,
            ..Default::default()
        };
        prompt.replace("été 🙂 bleu");
        for dpi in [96, 144] {
            let canvas = Canvas::new(dc, dpi, Palette::new(false));
            prompt.measure_stops(&canvas);
            assert_eq!(prompt.stops.len(), prompt.text.chars().count() + 1);
            assert!(
                prompt
                    .stops
                    .iter()
                    .all(|&(_, i)| prompt.text.is_char_boundary(i))
            );
            let x = |n: usize| prompt.origin + prompt.stops[n].0;
            let (start, end, inside) = (x(4), x(5), x(7));
            prompt.click(start, false, false);
            prompt.click(end, true, false);
            assert_eq!(&prompt.text[prompt.range()], "🙂");
            prompt.click(inside, false, true);
            assert_eq!(&prompt.text[prompt.range()], "bleu");
            let bounds = Rect(27, 0, 40, 24);
            prompt.draw(&canvas, bounds, true, Language::English);
            let origin = prompt.origin;
            assert!(origin < bounds.0);
            prompt.click(49, false, false);
            prompt.draw(&canvas, bounds, true, Language::English);
            assert_eq!(prompt.origin, origin);
        }
        unsafe {
            DeleteDC(dc);
        }
    }

    #[test]
    fn close_clears_three_turn_history_and_cancels_pending_reply() {
        let mut chat = Chat::default();
        for i in 1..=4 {
            chat.record(i.to_string(), "answer".into());
        }
        assert_eq!(chat.history.len(), 3);
        assert_eq!(chat.history[0].0, "2");
        let ticket = Arc::new(AtomicBool::new(false));
        chat.task = Some(Pending {
            ticket: ticket.clone(),
            work: Work::Ask,
        });
        assert_eq!(chat.button_label(A::Send), "ChatStop");
        chat.clear();
        assert_eq!(chat.button_label(A::Send), "ChatSend");
        assert!(ticket.load(Ordering::Acquire));
        assert!(chat.history.is_empty() && chat.transcript.is_empty());
    }
}
