//! Story pixels and playback live only while this overlay is visible.
mod gate;
use crate::{AppWindow, RUNTIME, run, tg, ui, video};
use oxigram_core::{
    stories::{self, Story},
    tr,
};
use slint::{ComponentHandle, Image, Model, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode};
use std::{
    cell::RefCell,
    time::{Duration, Instant},
};

#[derive(Default)]
struct State {
    gate: gate::Gate,
    rows: Vec<Story>,
    active: Option<Story>,
    player: Option<Box<dyn video::Player>>,
    job: Option<tokio::task::AbortHandle>,
    timer: Timer,
    first_frame: Option<Instant>,
    video_started: Option<Instant>,
}
thread_local! { static STATE: RefCell<State> = RefCell::default(); }

fn visible(ui: &AppWindow) -> bool {
    ui.get_stage() == "ready"
        && !tg().is_locked()
        && ui.window().is_visible()
        && !ui.window().is_minimized()
}

pub fn wire(window: &AppWindow) {
    window.on_open_stories(open);
    window.on_story_pick(pick);
    window.on_stories_back(|| {
        if STATE.with_borrow(|s| s.active.is_some()) {
            open()
        } else {
            close()
        }
    });
}

pub fn close() {
    STATE.with_borrow_mut(|s| {
        if let Some(job) = s.job.take() {
            job.abort();
        }
        s.gate.reset();
        s.timer.stop();
        s.player = None;
        s.active = None;
        s.rows.clear();
        s.first_frame = None;
        s.video_started = None;
    });
    if let Some(ui) = ui() {
        ui.set_stories_open(false);
        ui.set_stories_list(Default::default());
        ui.set_story_frame(Default::default());
        ui.set_story_title(Default::default());
        ui.set_story_note(Default::default());
    }
}

fn request<T: Send + 'static>(
    work: impl Future<Output = Option<T>> + Send + 'static,
    done: fn(&AppWindow, Option<T>),
) {
    let id = STATE.with_borrow(|s| s.gate.request);
    let task = RUNTIME.get().unwrap().spawn(async move {
        let result = tokio::time::timeout(Duration::from_secs(40), work)
            .await
            .ok()
            .flatten();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = ui().filter(visible)
                && ui.get_stories_open()
                && STATE.with_borrow(|s| s.gate.request == id)
            {
                done(&ui, result);
            }
        });
    });
    STATE.with_borrow_mut(|s| {
        s.job = Some(task.abort_handle());
        s.timer
            .start(TimerMode::Repeated, Duration::from_millis(250), move || {
                tick(id)
            });
    });
}

fn open() {
    close();
    let Some(ui) = ui().filter(visible) else {
        return;
    };
    ui.set_stories_open(true);
    ui.set_story_note(tr!("Loading…").into());
    request(stories::list(tg()), |ui, rows| {
        let Some(rows) = rows else {
            ui.set_story_note(tr!("Could not load stories").into());
            return;
        };
        STATE.with_borrow_mut(|s| {
            s.rows = rows;
            render_list(ui, s);
        });
    });
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn render_list(ui: &AppWindow, s: &mut State) {
    s.rows.retain(|r| r.expires > now());
    let labels: Vec<slint::SharedString> = s
        .rows
        .iter()
        .map(|r| {
            let name = if r.author.is_empty() {
                tr!("No name")
            } else {
                r.author.clone()
            };
            format!(
                "{}{}  ·  #{}",
                if r.unread { "●  " } else { "" },
                name,
                r.id
            )
            .into()
        })
        .collect();
    ui.set_story_note(
        if labels.is_empty() {
            tr!("No active stories")
        } else {
            tr!("Opening a story sends a view receipt to Telegram.")
        }
        .into(),
    );
    ui.set_stories_list(labels.as_slice().into());
}

fn pick(index: i32) {
    let Some(ui) = ui().filter(visible) else {
        return;
    };
    let Some(row) = STATE.with_borrow(|s| s.rows.get(index as usize).cloned()) else {
        return;
    };
    if row.expires <= now() {
        return;
    }
    ui.set_story_title(
        ui.get_stories_list()
            .row_data(index as usize)
            .unwrap_or_default(),
    );
    ui.set_stories_list(Default::default());
    ui.set_story_note(tr!("Loading…").into());
    STATE.with_borrow_mut(|s| {
        s.rows.clear();
        s.gate.reset();
        s.active = Some(row.clone());
    });
    request(
        async move {
            let content = row.load(tg()).await?;
            let media = if content.video {
                Payload::Video(content.bytes)
            } else {
                let mut reader = image::ImageReader::with_format(
                    std::io::Cursor::new(content.bytes),
                    image::ImageFormat::Jpeg,
                );
                let mut limits = image::Limits::default();
                limits.max_image_width = Some(1280);
                limits.max_image_height = Some(1280);
                limits.max_alloc = Some(8 * 1024 * 1024);
                reader.limits(limits);
                Payload::Photo(reader.decode().ok()?.into_rgba8())
            };
            Some((media, content.caption, content.expires))
        },
        |ui, result| {
            let Some((media, caption, expires)) = result else {
                unavailable(ui);
                return;
            };
            if now() >= expires {
                close();
                return;
            }
            STATE.with_borrow_mut(|s| {
                if let Some(row) = &mut s.active {
                    row.expires = expires;
                }
                ui.set_story_note(caption.into());
                match media {
                    Payload::Photo(img) => frame(ui, s, img.as_raw(), img.width(), img.height()),
                    Payload::Video(bytes) => {
                        #[cfg(any(windows, target_os = "macos"))]
                        {
                            s.player = video::open_memory(
                                bytes,
                                video::Options {
                                    autoplay: true,
                                    looped: false,
                                    muted: false,
                                    max_width: 540,
                                    max_height: 960,
                                },
                            )
                            .ok();
                        }
                        #[cfg(not(any(windows, target_os = "macos")))]
                        drop(bytes);
                        if s.player.is_some() {
                            s.video_started = Some(Instant::now());
                            let id = s.gate.request;
                            s.timer.start(
                                TimerMode::Repeated,
                                Duration::from_millis(if ui.video_mode() == video::Mode::Normal { 33 } else { 34 }),
                                move || tick(id),
                            );
                        } else {
                            unavailable(ui)
                        }
                    }
                }
            });
        },
    );
}

enum Payload {
    Photo(image::RgbaImage),
    Video(Vec<u8>),
}

fn unavailable(ui: &AppWindow) {
    ui.set_story_frame(Default::default());
    ui.set_story_note(tr!("Story unavailable").into());
}

fn frame(ui: &AppWindow, s: &mut State, bytes: &[u8], w: u32, h: u32) {
    ui.set_story_frame(Image::from_rgba8(
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(bytes, w, h),
    ));
    s.first_frame.get_or_insert_with(Instant::now);
}

fn tick(id: u64) {
    if STATE.with_borrow(|s| s.gate.request != id) {
        return;
    }
    let Some(ui) = ui().filter(visible) else {
        close();
        return;
    };
    let now = now();
    if STATE.with_borrow(|s| s.active.as_ref().is_some_and(|a| a.expires <= now)) {
        close();
        return;
    }
    STATE.with_borrow_mut(|s| {
        if s.rows.iter().any(|r| r.expires <= now) {
            render_list(&ui, s);
        }
        if let Some(player) = &mut s.player {
            let stalled = s.first_frame.is_none()
                && s.video_started
                    .is_some_and(|t| t.elapsed() > Duration::from_secs(10));
            let failed = stalled || player.error().is_some();
            let ended = failed || player.ended();
            if !failed && let Some(f) = player.frame(ui.video_mode()) {
                frame(&ui, s, &f.rgba, f.width, f.height);
            }
            if ended {
                s.player = None;
                s.video_started = None;
                s.timer.set_interval(Duration::from_millis(250));
                debug_assert!(s.timer.interval() == Duration::from_millis(250));
                if failed || s.first_frame.is_none() {
                    s.first_frame = None;
                    unavailable(&ui);
                    return;
                }
            }
        }
        let Some(row) = &s.active else { return };
        let shown = s
            .first_frame
            .is_some_and(|t| t.elapsed() >= Duration::from_millis(30));
        if s.gate.show(id, shown, now, row.expires) {
            let row = row.clone();
            run(
                async move {
                    tokio::time::timeout(Duration::from_secs(15), row.mark(tg()))
                        .await
                        .ok()
                        .flatten()
                },
                move |result| {
                    if result.is_none() && STATE.with_borrow(|s| s.gate.request == id) {
                        crate::menus::toast(tr!("Could not mark story viewed"));
                    }
                },
            );
        }
    });
}
