//! An explicit, local question about a single authenticated viewer frame.
//! Closing the panel or crossing a desktop boundary drops the conversation.
use crate::{
    App, Event,
    draw::*,
    model::{Action, Page, View},
    preferences::Language,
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
use windows_sys::Win32::{Graphics::GdiPlus as gp, UI::Input::KeyboardAndMouse::*};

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
}
use PanelAction as A;

#[derive(Default)]
struct Prompt {
    text: String,
    caret: usize,
    anchor: usize,
    high: Option<u16>,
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
        self.text.replace_range(range, &value);
        self.select(next, false);
    }
    fn edit(&mut self, key: u16, ctrl: bool, shift: bool) {
        let prev = self.text[..self.caret]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i);
        let next = self.caret
            + self.text[self.caret..]
                .chars()
                .next()
                .map_or(0, char::len_utf8);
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
    Answer(String, Result<String, Error>),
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
    menu: bool,
    scroll: i32,
    maximum: i32,
    transient: bool,
    desktop: i64,
    stream: u64,
}
impl Chat {
    fn pending(&self, work: Work) -> bool {
        self.task.as_ref().is_some_and(|p| p.work == work)
    }
    // Expose the same button labels and selection a sighted user sees. Account
    // names, conversation text and the live image stay out of the MSAA model.
    pub(super) fn button_label(&self, a: A) -> &'static str {
        match a {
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
    fn clear(&mut self) {
        self.task = None;
        self.history.clear();
        self.transcript.clear();
        self.prompt = Prompt::default();
        self.menu = false;
        self.scroll = 0;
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
            || !view.viewer.tools
            || view.page != Page::Screen
            || !view.status.connected
            || view.status.ending
            || !view.status.streaming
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
        run: impl FnOnce(&AtomicBool) -> Outcome + Send + 'static,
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
    pub fn chat_tick(&mut self) {
        if !self.view.chat.open {
            return;
        }
        if self.view.page != Page::Screen
            || !self.view.viewer.tools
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
        } else if self.view.chat.pending(Work::Ask) && self.chat_frame().is_none() {
            self.view.chat.task = None;
            self.view
                .chat
                .message(self.view.language.text("ChatStopped").into(), false, false);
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
        let frame = picture.frame.clone();
        let previous = chat.history.clone();
        let phone = self.view.viewer.phone;
        let chat = &mut self.view.chat;
        chat.prompt = Prompt::default();
        chat.message(text.clone(), true, false);
        chat.message(self.view.language.text("ChatLooking").into(), false, true);
        self.start_chat_work(Work::Ask, move |cancel| {
            let result = provider.ask(&text, &previous, frame, phone, cancel);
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
            A::Send if chat.pending(Work::Ask) => {
                chat.task = None;
                chat.message(lang.text("ChatStopped").into(), false, false);
            }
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
        let work = chat.task.take().unwrap().work;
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
                    Error::SignIn => "ChatSignAgain",
                    Error::Restricted => "ChatDenied",
                    Error::Limit => "ChatLimit",
                    Error::InvalidReply => "ChatInvalid",
                    Error::Unsupported => "ChatUnsupported",
                    Error::Cancelled => "ChatStopped",
                    Error::Unavailable => "ChatUnavailable",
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
            && unsafe { GetKeyState(VK_CONTROL as i32) } >= 0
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
        let ctrl = unsafe { GetKeyState(VK_CONTROL as i32) } < 0;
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
        if key == VK_TAB || (chat.menu && matches!(key, VK_DOWN | VK_UP)) {
            let options = self
                .view
                .areas
                .iter()
                .filter_map(|&(_, a)| match a {
                    Action::ChatPanel(A::Transcript) => None,
                    Action::ChatPanel(item)
                        if !chat.menu
                            || matches!(
                                item,
                                A::Another | A::Account(_) | A::Usage | A::SignOut
                            ) =>
                    {
                        Some(a)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            if !options.is_empty() {
                let prev = shift || key == VK_UP;
                let index = options.iter().position(|&a| Some(a) == self.view.focus);
                let next = match index {
                    Some(i) if prev => (i + options.len() - 1) % options.len(),
                    Some(i) => (i + 1) % options.len(),
                    None if prev => options.len() - 1,
                    None => 0,
                };
                self.view.focus = Some(options[next]);
            }
            return true;
        }
        let focus = match self.view.focus {
            Some(Action::ChatPanel(a)) => Some(a),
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
            self.chat_scroll(if key == VK_PRIOR { 5 } else { -5 });
            return true;
        }
        if !chat.menu && chat.accounts.signed_in && focus == Some(A::Prompt) {
            let prompt = &mut chat.prompt;
            match key {
                VK_C | VK_X if ctrl => {
                    let text = &prompt.text[prompt.range()];
                    if !text.is_empty()
                        && crate::clipboard::write_text(self.hwnd, text).is_ok()
                        && key == VK_X
                    {
                        prompt.replace("");
                    }
                }
                VK_V if ctrl => {
                    if let Ok(value) = crate::clipboard::read_text(self.hwnd) {
                        prompt.replace(&value.replace("\r\n", " ").replace(['\r', '\n'], " "));
                    }
                }
                _ => prompt.edit(key, ctrl, shift),
            }
        }
        true
    }
}

impl Prompt {
    fn draw(&self, c: &Canvas, b: Rect, focused: bool, lang: Language) {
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
        let x = b.0 - (caret + 2 - b.2).max(0);
        if focused {
            let range = self.range();
            if range.is_empty() {
                c.fill(Rect(x + caret, b.1 + 2, 1, b.3 - 4), p.text);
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
        let messages = Rect(x + 1, y + 49, w - 1, h - 131);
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
        chat.scroll = chat.scroll.min(chat.maximum);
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
        if chat.maximum > 0 {
            let bar =
                ((messages.3 as i64 * messages.3 as i64 / total.max(1) as i64) as i32).max(12);
            let top = ((messages.3 - bar) as i64 * chat.scroll as i64 / chat.maximum as i64) as i32;
            c.fill(Rect(x + w - 8, messages.1 + top, 5, bar), p.border);
        }
        c.unclip(clip);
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
            items.extend([
                ("", None, false),
                (lang.text("ViewOnly"), None, true),
                (lang.text("ChatAsk"), None, false),
                (lang.text("ChatAuto"), None, false),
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
