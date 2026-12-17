//! Windows voice notes: the worker owns the stream; dropping the UI session
//! disconnects both channels, so late results cannot populate a new draft.
mod capture;
mod draft;
pub(crate) mod inputs;

use crate::{AppWindow, menus::toast, messages::Compose, run, tg, ui, with_app};
use capture::Event;
use draft::{Draft, Target};
use oxigram_core::{actions, tr};
use slint::ComponentHandle;
use std::{
    cell::RefCell,
    sync::mpsc,
    time::{Duration, Instant},
};

struct Session {
    draft: Draft,
    stop: mpsc::Sender<()>,
    events: mpsc::Receiver<Event>,
    started: Option<Instant>,
    _timer: slint::Timer,
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
}

fn target(window: &AppWindow) -> Option<Target> {
    if window.get_stage() != "ready"
        || tg().is_locked()
        || !window.get_chat_open()
        || !window.get_chat_can_post()
        || !window.get_voice_id().is_empty()
        || !window.window().is_visible()
        || window.window().is_minimized()
    {
        return None;
    }
    with_app(|app| {
        let reply = match app.compose {
            Compose::Edit(_) => return None,
            Compose::Reply(id) => Some(id),
            Compose::None => app.thread,
        };
        Some((app.chat?, app.generation, reply))
    })
    .flatten()
}

pub fn cancel() {
    if SESSION.take().is_some()
        && let Some(window) = ui()
    {
        window.set_note_state(Default::default());
        window.set_note_seconds(0);
    }
}

pub fn wire(window: &AppWindow) {
    window.set_note_available(true);
    window.on_note_start(start);
    window.on_note_cancel(cancel);
    window.on_note_stop(|| {
        if let Some(window) = ui()
            && window.get_note_state() == "recording"
        {
            window.set_note_state("encoding".into());
            SESSION.with_borrow(|s| {
                if let Some(s) = s {
                    let _ = s.stop.send(());
                }
            });
        }
    });
    window.on_note_send(send);
}

fn start() {
    let Some(window) = ui() else { return };
    let Some(target) = target(&window) else {
        return;
    };
    if !window.get_note_state().is_empty()
        || !window.get_composer_text().is_empty()
        || window.get_note_sending()
    {
        return;
    }
    let Some(microphone) = with_app(|app| app.settings.microphone.clone()) else { return };
    let (stop, commands) = mpsc::channel();
    let (tx, events) = mpsc::channel();
    if std::thread::Builder::new()
        .name("voice-note".into())
        .stack_size(4 << 20)
        .spawn(move || {
            let result = capture::record(commands, &tx, &microphone).unwrap_or(Event::Failed);
            let _ = tx.send(result);
        })
        .is_err()
    {
        toast(tr!("Recording failed. Check microphone access."));
        return;
    }
    window.set_note_state("starting".into());
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), tick);
    SESSION.set(Some(Session {
        draft: Draft::new(target),
        stop,
        events,
        started: None,
        _timer: timer,
    }));
}

fn tick() {
    let Some(window) = ui() else { return cancel() };
    let current = target(&window);
    let error = SESSION.with_borrow_mut(|session| {
        let s = session.as_mut()?;
        if Some(s.draft.target) != current {
            return Some(String::new());
        }
        if s.draft.ready.is_some() {
            return None;
        }
        if let Some(at) = s.started {
            window.set_note_seconds(at.elapsed().as_secs().min(60) as i32);
        }
        match s.events.try_recv() {
            Ok(Event::Started) => {
                s.started = Some(Instant::now());
                window.set_note_state("recording".into());
            }
            Ok(Event::Encoding) => window.set_note_state("encoding".into()),
            Ok(Event::Ready(bytes, seconds)) => {
                s.draft.ready = Some((bytes, seconds));
                window.set_note_seconds(seconds as i32);
                window.set_note_state("ready".into());
            }
            Ok(Event::Unavailable) => return Some(tr!("Microphone unavailable or ambiguous. Choose another in settings.")),
            Ok(Event::TooShort) => return Some(tr!("Recording too short")),
            Ok(Event::EncodingFailed) => return Some(tr!("Could not encode voice message")),
            Ok(Event::Failed) | Err(mpsc::TryRecvError::Disconnected) => {
                return Some(tr!("Recording failed. Check microphone access."));
            }
            Err(mpsc::TryRecvError::Empty) => (),
        }
        None
    });
    if let Some(message) = error {
        cancel();
        if !message.is_empty() {
            toast(message);
        }
    }
}

fn send() {
    let Some(window) = ui() else { return };
    if window.get_note_state() != "ready" || window.get_note_sending() {
        return;
    }
    let current = target(&window);
    let data = SESSION.with_borrow_mut(|s| s.as_mut()?.draft.take(current));
    cancel();
    let (Some((peer, _, reply)), Some((bytes, seconds))) = (current, data) else {
        return;
    };
    window.set_note_sending(true);
    run(
        actions::send_voice(tg(), peer, reply, bytes, seconds),
        move |result| {
            let Some(window) = ui() else { return };
            window.set_note_sending(false);
            if window.get_stage() != "ready" || tg().is_locked() {
                return;
            }
            match result {
                Ok(row) => {
                    let same = target(&window) == current;
                    with_app(|app| {
                        if same && matches!(app.compose, Compose::Reply(_)) {
                            app.compose = Compose::None;
                            window.set_bar_mode(Default::default());
                        }
                        app.add_message(row);
                    });
                }
                Err(_) => toast(tr!("Voice message delivery not confirmed. Check the chat.")),
            }
        },
    );
}
