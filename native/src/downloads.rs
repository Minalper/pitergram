//! A single preemptible transfer keeps the rate cap global across explicit saves.
use crate::{AppWindow, DownloadRow, files, format, menus, tg, ui, with_app};
use oxigram_core::{
    downloads::{self, Attachment, Request},
    store::chats::MessageRow,
    tr,
};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    time::SystemTime,
};
use tokio::sync::oneshot;

#[derive(Default, PartialEq, Eq, PartialOrd, Ord, Copy, Clone)]
enum State {
    #[default]
    Ready,
    Paused,
    Failed,
    Done,
}

#[derive(Default)]
struct Row {
    id: i32,
    name: String,
    chat: String,
    kind: String,
    priority: i32,
    state: State,
    bytes: u64,
    total: u64,
}

fn next<'a>(rows: impl Iterator<Item = &'a Row>) -> Option<i32> {
    rows.filter(|r| r.state == State::Ready)
        .min_by_key(|r| (-r.priority, r.id))
        .map(|r| r.id)
}

fn sort(rows: &mut [&Row], mode: i32) {
    rows.sort_by_cached_key(|r| match mode {
        1 => (r.kind.to_lowercase(), State::Ready, 0, r.id),
        2 => (r.chat.to_lowercase(), State::Ready, 0, r.id),
        _ => (String::new(), r.state, -r.priority, r.id),
    });
}

struct Job {
    row: Row,
    request: Request,
    saved: Option<PathBuf>,
}
impl Job {
    fn key(&self) -> (i64, i32) {
        self.request.original.key()
    }
}

#[derive(Default)]
struct Queue {
    jobs: Vec<Job>,
    serial: i32,
    active: Option<(i32, Option<oneshot::Sender<()>>)>,
    limit: u32,
    order: i32,
}
thread_local! {
    static QUEUE: RefCell<Queue> = RefCell::default();
    static EPOCH: Cell<u64> = const { Cell::new(0) };
}

pub fn epoch() -> u64 {
    EPOCH.get()
}

pub fn allowed() -> bool {
    ui().is_some_and(|w| w.get_stage() == "ready" && !w.get_space_secondary()) && !tg().is_locked()
}

pub fn clear(w: &AppWindow) {
    EPOCH.set(epoch().wrapping_add(1));
    QUEUE.set(Queue::default()); // dropping the sender also cancels the worker
    w.set_downloads_open(false);
    w.set_download_rows(Default::default());
    w.set_download_sort(0);
    w.set_download_limit(0);
}

pub fn busy() -> bool {
    QUEUE.with_borrow(|q| q.active.is_some() || q.jobs.iter().any(|j| j.row.state == State::Ready))
}

pub fn card(key: (i64, i32)) -> Option<(i32, f32, u64)> {
    QUEUE.with_borrow(|q| {
        let r = &q.jobs.iter().find(|j| j.key() == key)?.row;
        match r.state {
            State::Ready => Some((
                1,
                r.bytes.min(r.total) as f32 / r.total.max(1) as f32,
                r.bytes,
            )),
            State::Done => None,
            _ => Some((0, 0., 0)),
        }
    })
}

pub fn click(key: (i64, i32)) -> bool {
    let entry = QUEUE.with_borrow(|q| {
        q.jobs
            .iter()
            .find(|j| j.key() == key && j.row.state != State::Done)
            .map(|j| (j.row.id, j.row.state))
    });
    let Some((id, state)) = entry else {
        return false;
    };
    action(
        id,
        if state == State::Ready {
            "remove"
        } else {
            "toggle"
        },
    );
    true
}

pub fn enqueue(
    m: &MessageRow,
    original: Attachment,
    dir: PathBuf,
    name: String,
    replace: Option<SystemTime>,
) {
    if !allowed() || original.key() != (m.peer_id, m.id)
        || (crate::chat_password::protected(m.peer_id) && with_app(|a| a.chat) != Some(Some(m.peer_id)))
    {
        return;
    }
    let peer = m.peer_id;
    let Some(chat) = with_app(|app| {
        app.dialog(peer)
            .map(|d| d.title.clone())
            .unwrap_or_else(|| peer.to_string())
    }) else {
        return;
    };

    let kind = if m.kind == "document" {
        name.rsplit_once('.')
            .map(|(_, s)| s.to_uppercase())
            .unwrap_or_else(|| tr!("File"))
    } else {
        m.kind.clone()
    };
    let request = Request::new(original, dir, name, replace);
    QUEUE.with_borrow_mut(|q| {
        q.jobs.retain(|j| j.key() != (peer, m.id));
        q.serial += 1;
        let row = Row {
            id: q.serial,
            name: request.name.clone(),
            kind,
            chat,
            total: m.file_size.max(0) as u64,
            ..Row::default()
        };
        q.jobs.push(Job {
            row,
            request,
            saved: None,
        });
    });
    pump();
    files::refresh(peer, m.id);
}

pub fn wire(w: &AppWindow) {
    w.on_download_action(|id, cmd| action(id, cmd.as_str()));
}

fn action(id: i32, cmd: &str) {
    let Some(w) = ui() else { return };
    if cmd == "clear" {
        files::clear(&w);
        return;
    }
    if !allowed() {
        return;
    }
    if cmd == "open" {
        w.set_downloads_open(true);
    }
    let changed = QUEUE.with_borrow_mut(|q| {
        match cmd {
            "open" => (),
            "sort" => q.order = id.clamp(0, 2),
            "limit" => {
                q.limit = match q.limit {
                    0 => 256,
                    256 => 1024,
                    1024 => 4096,
                    _ => 0,
                };
                if let Some((_, stop)) = &mut q.active {
                    stop.take();
                }
            }
            _ => {
                let index = q.jobs.iter().position(|j| j.row.id == id)?;
                let j = &mut q.jobs[index];
                let key = j.key();
                let r = &mut j.row;
                match cmd {
                    "remove" => {
                        q.jobs.remove(index);
                    }
                    "priority" => r.priority = if r.priority == 1 { -1 } else { r.priority + 1 },
                    "toggle" if r.state == State::Done => {
                        if let Some(path) = &j.saved
                            && downloads::regular(path)
                        {
                            files::reveal(path);
                        }
                    }
                    "toggle" => {
                        r.state = if r.state == State::Ready {
                            State::Paused
                        } else {
                            State::Ready
                        }
                    }
                    _ => return None,
                }
                return Some(key);
            }
        }
        None
    });
    pump();
    if let Some((peer, id)) = changed {
        files::refresh(peer, id);
    }
}

fn pump() {
    if !allowed() {
        return;
    }
    let generation = epoch();
    QUEUE.with_borrow_mut(|q| {
        let wanted = next(q.jobs.iter().map(|j| &j.row));
        if let Some((id, stop)) = &mut q.active {
            // Wait for the old file handle to close before starting the next request.
            if Some(*id) != wanted {
                stop.take();
            }
            return;
        }
        let Some(id) = wanted else { return };
        let Some(job) = q.jobs.iter().find(|j| j.row.id == id) else {
            return;
        };
        let request = job.request.clone();
        let key = job.key();
        let limit = q.limit;
        let (stop, stopped) = oneshot::channel();
        q.active = Some((id, Some(stop)));
        crate::run(
            async move {
                let mut last = None;
                let transfer = downloads::save(tg(), request, limit, move |bytes, size| {
                    let step = size
                        .filter(|n| *n != 0)
                        .map_or(bytes >> 18, |n| bytes.saturating_mul(100) / n);
                    if last.replace(step) == Some(step) {
                        return;
                    }
                    let _ = slint::invoke_from_event_loop(move || {
                        if generation != epoch() || !allowed() {
                            return;
                        }
                        QUEUE.with_borrow_mut(|q| {
                            if let Some(j) = q.jobs.iter_mut().find(|j| j.row.id == id) {
                                j.row.bytes = bytes;
                                if let Some(total) = size {
                                    j.row.total = total;
                                }
                            }
                        });
                        files::refresh(key.0, key.1);
                        render();
                    });
                });
                tokio::select! { biased; _ = stopped => None, result = transfer => Some(result) }
            },
            move |result| {
                if generation != epoch() {
                    return;
                }
                if !allowed() {
                    if let Some(w) = ui() {
                        files::clear(&w);
                    }
                    return;
                }
                let error = QUEUE.with_borrow_mut(|q| {
                    q.active = None;
                    let j = q.jobs.iter_mut().find(|j| j.row.id == id)?;
                    match result? {
                        Ok(path) => {
                            if let Some(name) = path.file_name() {
                                j.row.name = name.to_string_lossy().into_owned();
                            }
                            files::saved(key, path.clone());
                            j.saved = Some(path);
                            j.row.state = State::Done;
                            None
                        }
                        Err(err) => {
                            j.row.state = State::Failed;
                            Some(err)
                        }
                    }
                });
                if let Some(err) = error {
                    menus::toast(&format::error(&err));
                }
                files::refresh(key.0, key.1);
                pump();
            },
        );
    });
    render();
}

fn render() {
    let Some(w) = ui().filter(|w| w.get_downloads_open()) else {
        return;
    };
    QUEUE.with_borrow(|q| {
        w.set_download_sort(q.order);
        w.set_download_limit(q.limit as i32);
        let current = with_app(|a| a.chat).flatten();
        let mut rows: Vec<_> = q.jobs.iter()
            .filter(|j| current == Some(j.key().0) || !crate::chat_password::protected(j.key().0))
            .map(|j| &j.row).collect();
        sort(&mut rows, q.order);
        let model: Vec<_> = rows
            .into_iter()
            .map(|r| {
                let (state, label) = match r.state {
                    State::Ready if q.active.as_ref().is_some_and(|a| a.0 == r.id) => {
                        ("active", tr!("Downloading…"))
                    }
                    State::Ready => ("waiting", tr!("Queued")),
                    State::Paused => ("paused", tr!("Paused")),
                    State::Failed => ("failed", tr!("Failed")),
                    State::Done => ("done", tr!("Done")),
                };
                let bytes = menus::format_size(r.bytes);
                let size = if r.total > 0 {
                    format!("{bytes} / {}", menus::format_size(r.total))
                } else {
                    bytes
                };
                DownloadRow {
                    id: r.id,
                    priority: r.priority,
                    state: state.into(),
                    name: format!("{} · {}", r.name, r.chat).into(),
                    detail: format!("{label} · {size} · {}", r.kind).into(),
                }
            })
            .collect();
        w.set_download_rows(slint::ModelRc::new(slint::VecModel::from(model)));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn priority_preempts_fifo_and_sort_is_display_only() {
        let rows = &mut [
            Row {
                id: 1,
                chat: "Bob".into(),
                kind: "zip".into(),
                ..Row::default()
            },
            Row {
                id: 2,
                chat: "Carl".into(),
                kind: "pdf".into(),
                ..Row::default()
            },
            Row {
                id: 3,
                chat: "Ana".into(),
                kind: "txt".into(),
                ..Row::default()
            },
        ];
        assert_eq!(next(rows.iter()), Some(1));
        rows[1].priority = 1;
        assert_eq!(next(rows.iter()), Some(2));
        rows[1].state = State::Paused;
        assert_eq!(next(rows.iter()), Some(1));
        let mut view: Vec<_> = rows.iter().collect();
        sort(&mut view, 1);
        assert_eq!(view[0].id, 2);
        sort(&mut view, 2);
        assert_eq!(view[0].id, 3);
        assert_eq!(next(rows.iter()), Some(1));
    }
}
