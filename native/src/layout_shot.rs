//! Renders the main window offscreen to PNG files, to check the layout at a
//! given window size without a screen. Run by hand:
//! `OXIGRAM_SHOT_DIR=some/folder cargo test -p oxigram-native layout_shot -- --ignored`

use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{AppWindow, DialogItem, ProfileLine};

struct Offscreen(Rc<MinimalSoftwareWindow>);

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

fn save(window: &MinimalSoftwareWindow, width: u32, height: u32, path: &std::path::Path) {
    let mut buffer = vec![Rgb565Pixel(0); (width * height) as usize];
    window.request_redraw();
    window.draw_if_needed(|renderer| {
        renderer.render(&mut buffer, width as usize);
    });
    let mut image = image::RgbImage::new(width, height);
    for (pixel, px) in image.pixels_mut().zip(&buffer) {
        let v = px.0;
        let r = ((v >> 11) & 0x1f) as u8;
        let g = ((v >> 5) & 0x3f) as u8;
        let b = (v & 0x1f) as u8;
        *pixel = image::Rgb([r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2]);
    }
    if path.ends_with("shot-update-about.png") {
        assert_eq!(image.get_pixel(4, 94), image.get_pixel(334, 94), "update card overflows");
        assert_ne!(image.get_pixel(4, 94), image.get_pixel(16, 94), "update card shifted");
    }
    image.save(path).unwrap();
}

#[test]
fn lock_clears_folder_editor_and_delete_confirmation() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window))).unwrap();
    let ui = AppWindow::new().unwrap();
    ui.set_stage("ready".into());
    ui.set_accounts_open(true);
    ui.set_folders_open(true);
    ui.set_folders_busy(true);
    ui.set_folder_index(1);
    ui.set_folder_name("Private".into());
    ui.set_confirm_open(true);
    ui.set_confirm_text("Delete Private?".into());
    ui.set_proxy_open(true);
    ui.set_proxy_busy(true);
    ui.set_proxy_host("private.example".into());
    ui.set_proxy_user("user".into());
    ui.set_proxy_pass("password".into());
    ui.set_proxy_secret("secret".into());
    ui.set_schedule_open(true);
    ui.set_schedule_draft("Private".into());
    ui.set_chat_password_mode("unlock".into());
    ui.set_chat_password_error("Private".into());
    ui.set_chat_password_busy(true);
    ui.set_poll_id(45);
    ui.set_poll_question("Private".into());
    ui.set_downloads_open(true);
    ui.set_schedule_uncertain(false);
    ui.set_schedule_date("2030-06-01 12:30".into());
    ui.set_schedule_rows(ModelRc::new(VecModel::from(vec![crate::ScheduledRow {
        preview: "Private".into(), ..Default::default()
    }])));
    ui.set_space_open(true);
    ui.set_space_selected(0);
    ui.set_space_dates(ModelRc::new(VecModel::from(vec![slint::SharedString::from("12:43")])));
    ui.set_space_lines(ModelRc::new(VecModel::from(vec![crate::SpaceLine {
        text: "Private".into(), ..Default::default()
    }])));
    crate::clear_account_modals(&ui);
    assert!(ui.get_chat_password_mode().is_empty() && ui.get_chat_password_error().is_empty());
    assert!(!ui.get_chat_password_busy());
    assert_eq!(ui.get_poll_id(), 0);
    assert!(ui.get_poll_question().is_empty() && !ui.get_downloads_open());
    assert!(!ui.get_space_open());
    assert_eq!(ui.get_space_selected(), -1);
    assert_eq!(slint::Model::row_count(&ui.get_space_dates()), 0);
    assert_eq!(slint::Model::row_count(&ui.get_space_lines()), 0);
    ui.set_stage("locked".into());
    assert!(!ui.get_proxy_open() && !ui.get_proxy_busy());
    assert!(ui.get_proxy_host().is_empty() && ui.get_proxy_user().is_empty());
    assert!(ui.get_proxy_pass().is_empty() && ui.get_proxy_secret().is_empty());
    assert!(!ui.get_accounts_open());
    assert!(!ui.get_schedule_open() && ui.get_schedule_date().is_empty());
    assert!(ui.get_schedule_draft().is_empty() && ui.get_schedule_uncertain());
    assert_eq!(slint::Model::row_count(&ui.get_schedule_rows()), 0);
    assert!(!ui.get_folders_open() && !ui.get_folders_busy() && !ui.get_confirm_open());
    assert_eq!(ui.get_folder_index(), -1);
    assert!(ui.get_folder_name().is_empty() && ui.get_confirm_text().is_empty());
}

#[test]
fn websocket_keeps_only_the_previous_servers_credentials() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window))).unwrap();
    let ui = AppWindow::new().unwrap();
    ui.set_proxy_kind("websocket".into());
    ui.set_proxy_user("alice".into());
    ui.set_proxy_pass("password".into());
    ui.set_proxy_secret("ab".repeat(16).into());
    for kind in ["mtproto", "http", "socks5"] {
        ui.set_proxy_previous_kind(kind.into());
        let raw = serde_json::to_vec(&crate::proxy::from_ui(&ui)).unwrap();
        let saved: oxigram_core::proxy::ProxyConfig = serde_json::from_slice(&raw).unwrap();
        assert!(saved.is_websocket());
        assert_eq!(saved.previous_kind, kind);
        if kind == "mtproto" {
            assert_eq!(saved.secret, "ab".repeat(16));
            assert!(saved.username.is_empty() && saved.password.is_empty());
        } else {
            assert!(saved.secret.is_empty());
            assert_eq!((saved.username.as_str(), saved.password.as_str()), ("alice", "password"));
        }
    }
}

#[test]
#[ignore]
fn layout_shot() {
    let Ok(dir) = std::env::var("OXIGRAM_SHOT_DIR") else { return };
    let dir = std::path::PathBuf::from(dir);
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).unwrap();
    let ui = AppWindow::new().unwrap();
    let look = crate::settings::Settings { accent: 2, animations: false, ..Default::default() };
    crate::settings::show_look(&ui, look.clone());
    let theme = ui.global::<crate::Theme>();
    assert_eq!(theme.get_family().as_str(), look.font_family);
    assert!(!theme.get_motion());
    theme.set_can_pick_font(cfg!(any(windows, target_os = "macos")));
    ui.set_saver_options(ModelRc::new(VecModel::from(look.options())));
    ui.set_stage("ready".into());
    let dialogs: Vec<DialogItem> = (0..14)
        .map(|i| DialogItem {
            title: format!("Чат {i} 🇩🇪🇫🇷 с длинным названием").into(),
            initial: "Ч".into(),
            preview: "Последнее сообщение в этом чате, довольно длинное, чтобы обрезаться".into(),
            time: "12:34".into(),
            unread: if i % 3 == 0 { 5 } else { 0 },
            kind: "channel".into(),
            active: i == 2,
            ..Default::default()
        })
        .collect();
    ui.set_dialogs(ModelRc::new(VecModel::from(dialogs)));
    ui.set_chat_open(true);
    ui.set_chat_title("Канал 🇷🇺🇺🇦🇰🇿🏴󠁧󠁢󠁥󠁮󠁧󠁿 с длинным названием 😀".into());
    let lines = vec![
        ProfileLine {
            value: "Описание канала: https://example.com/a/very/long/link/without/any/spaces/that/goes/on/and/on/and/on/forever".into(),
            label: "Описание".into(),
        },
        ProfileLine { value: "@channel_name".into(), label: "Ссылка".into() },
    ];
    ui.set_info_lines(ModelRc::new(VecModel::from(lines)));
    let messages: Vec<crate::MessageItem> = (0..4)
        .map(|i| crate::MessageItem {
            id: i,
            text: "Пост канала с довольно длинным текстом, чтобы он переносился на несколько строк и занимал ширину колонки целиком. https://example.com/very/long/link/without/spaces/at/all/that/goes/on/and/on".into(),
            time: "12:00".into(),
            wide: i % 2 == 0,
            outgoing: i == 3,
            multiline: true,
            tail: true,
            media: if i == 5 { "Фото".into() } else { "".into() },
            linked: i == 1,
            buttons: if i == 2 {
                let key = |text: &str, link: bool, row: i32, col: i32| crate::KeyButton { text: text.into(), link, row, col };
                ModelRc::new(VecModel::from(vec![
                    crate::ButtonRow { items: ModelRc::new(VecModel::from(vec![key("Купить", false, 0, 0), key("Сайт", true, 0, 1)])) },
                    crate::ButtonRow { items: ModelRc::new(VecModel::from(vec![key("Подробнее о магазине", false, 1, 0)])) },
                ]))
            } else {
                Default::default()
            },
            reply: i >= 2,
            reply_who: if i == 3 { "Вы".into() } else { "Иван Петров".into() },
            reply_text: "Текст сообщения, на которое ответили, длинный, чтобы обрезаться в одну строку".into(),
            rich: if i == 1 {
                let text = "Ссылки: example.com/page и скрытая ссылка, @durov, #новости 😀\n\n  Вторая строка (1. не список) *не жирный*";
                let entities = [
                    oxigram_core::store::chats::Entity { kind: "url".into(), offset: 8, length: 16, target: None },
                    oxigram_core::store::chats::Entity {
                        kind: "textUrl".into(),
                        offset: 27,
                        length: 14,
                        target: Some("https://x.org".into()),
                    },
                    oxigram_core::store::chats::Entity { kind: "mention".into(), offset: 43, length: 6, target: None },
                    oxigram_core::store::chats::Entity { kind: "hashtag".into(), offset: 51, length: 8, target: None },
                ];
                slint::StyledText::from_markdown(&crate::links::markdown(text, &entities).unwrap()).unwrap()
            } else {
                Default::default()
            },
            media_w: if i == 5 { 600.0 } else { 0.0 },
            media_h: if i == 5 { 400.0 } else { 0.0 },
            files: if i >= 2 {
                ModelRc::new(VecModel::from(
                    (0..3)
                        .map(|state| crate::FileItem {
                            id: i,
                            name: format!("Отчёт за квартал номер {state} с длинным именем.pdf").into(),
                            ext: "PDF".into(),
                            size: if state == 1 { "0,4 МБ из 1,2 МБ".into() } else { "1,2 МБ".into() },
                            state,
                            progress: 0.33,
                        })
                        .collect::<Vec<_>>(),
                ))
            } else {
                Default::default()
            },
            ..Default::default()
        })
        .collect();
    ui.set_messages(ModelRc::new(VecModel::from(messages)));
    ui.set_info_title("Канал".into());
    assert!(!theme.get_chaos() && !theme.get_rainbow());
    ui.invoke_chat_transition();
    ui.invoke_arrive(77);
    assert_eq!(theme.get_arrival(), 0.0);
    theme.set_motion(true);
    ui.invoke_arrive(77);
    assert_eq!(theme.get_arrival_id(), 77);
    assert!(theme.get_arrival() > 0.0);
    ui.invoke_chat_transition();
    assert_eq!(theme.get_arrival(), 0.0);
    theme.set_motion(false);
    for (width, height) in [(1690u32, 900u32), (1352, 800), (1170, 800), (1100, 800), (900, 700)] {
        window.set_size(slint::PhysicalSize::new(width, height));
        ui.show().unwrap();
        for open in [false, true] {
            ui.set_info_open(open);
            save(&window, width, height, &dir.join(format!("shot-{width}-{}.png", if open { "info" } else { "plain" })));
        }
    }
    // The proxy window, with a server and with the WebSocket bypass.
    window.set_size(slint::PhysicalSize::new(1100, 800));
    ui.set_info_open(false);
    ui.set_folders_open(true);
    ui.set_folder_index(0);
    save(&window, 1100, 800, &dir.join("shot-folders.png"));
    ui.set_folders_open(false);
    assert_eq!(ui.get_folder_rail_width(), 0.0);
    let tabs = ["Все чаты", "Работа", "Семья", "Новости", "Мои любимые каналы", "Общая", "Боты", "Игры", "Чтение", "Дизайн", "Заказы", "Хобби"];
    ui.set_folder_tabs(ModelRc::new(VecModel::from(tabs.iter().enumerate().map(|(i, title)| crate::FolderTab {
        title: (*title).into(), unread: if i == 2 { 1234 } else { i as i32 }, on: i == 1,
    }).collect::<Vec<_>>())));
    assert!(ui.get_folder_rail_width() > 0.0);
    let picked = Rc::new(std::cell::Cell::new(-1));
    let clicked = picked.clone();
    ui.on_pick_folder(move |index| clicked.set(index));
    let moved = Rc::new(std::cell::Cell::new((0, 0)));
    let drag = moved.clone();
    ui.on_reorder_folder(move |a, b| drag.set((a, b)));
    for (w, h) in [(1100, 800), (640, 480)] {
        window.set_size(slint::PhysicalSize::new(w,h));
        save(&window, w, h, &dir.join(format!("shot-rail-{w}.png")));
        let position = slint::LogicalPosition::new(32.0, 100.0);
        let button = slint::platform::PointerEventButton::Left;
        use slint::platform::WindowEvent;
        picked.set(-1);
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        assert_eq!(picked.get(), 1);
        moved.set((0, 0));
        let end = slint::LogicalPosition::new(32.0, 170.0);
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerMoved { position: end });
        window.dispatch_event(WindowEvent::PointerReleased { position: end, button });
        assert_eq!(moved.get(), (1, 2));
        if w == 640 {
            window.dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: -380.0 });
            slint::platform::update_timers_and_animations();
            save(&window, w, h, &dir.join("shot-rail-bottom.png"));
            window.dispatch_event(WindowEvent::PointerPressed { position, button });
            window.dispatch_event(WindowEvent::PointerReleased { position, button });
            assert!(picked.get() > 1, "wheel must scroll folders");
        }
    }
    ui.set_stage("locked".into());
    assert_eq!(ui.get_folder_rail_width(), 0.0);
    ui.set_folder_tabs(Default::default());
    ui.set_space_selected(0);
    ui.set_space_dates(ModelRc::new(VecModel::from(vec![slint::SharedString::from("12:43"), "11:25".into()])));
    ui.set_space_chats(ModelRc::new(VecModel::from(vec![crate::SpaceChat {
        title: "Проект".into(), preview: "Планы на неделю".into(), paused: true,
        initial: "П".into(), tint: crate::format::avatar_color(1),
    }, crate::SpaceChat {
        title: "Алексей".into(), preview: "До встречи!".into(), paused: false,
        initial: "А".into(), tint: crate::format::avatar_color(2),
    }])));
    ui.set_space_lines(ModelRc::new(VecModel::from(vec![crate::SpaceLine {
        sender: "Наташа".into(), text: "Планы на неделю".into(), date: "12:43".into(), outgoing: false,
    }, crate::SpaceLine {
        sender: "Вы".into(), text: "Что обсудим на встрече?".into(), date: "12:42".into(), outgoing: true,
    }])));
    crate::i18n::set_language("ru");
    ui.set_space_secondary(true);
    ui.set_space_has_code(true);
    ui.set_space_open(true);
    let action = Rc::new(std::cell::RefCell::new(String::new()));
    let result = action.clone();
    ui.on_space_action(move |a,i| *result.borrow_mut() = if a == "select" { format!("select:{i}") } else { a.to_string() });
    window.set_size(slint::PhysicalSize::new(640,480));
    save(&window, 640, 480, &dir.join("shot-space-locked.png"));
    let position = slint::LogicalPosition::new(76.0, 148.0);
    let button = slint::platform::PointerEventButton::Left;
    window.dispatch_event(slint::platform::WindowEvent::PointerPressed { position, button });
    window.dispatch_event(slint::platform::WindowEvent::PointerReleased { position, button });
    assert_eq!(&*action.borrow(), "select:1");
    window.set_size(slint::PhysicalSize::new(1100,800));
    save(&window, 1100, 800, &dir.join("shot-space-desktop.png"));
    window.set_size(slint::PhysicalSize::new(640,480));
    save(&window, 640, 480, &dir.join("shot-space-locked.png"));
    let position = slint::LogicalPosition::new(560.0, 30.0);
    let button = slint::platform::PointerEventButton::Left;
    window.dispatch_event(slint::platform::WindowEvent::PointerPressed { position, button });
    window.dispatch_event(slint::platform::WindowEvent::PointerReleased { position, button });
    assert_eq!(&*action.borrow(), "close");
    ui.set_space_secondary(false);
    ui.set_stage("ready".into());
    save(&window, 640, 480, &dir.join("shot-space-settings.png"));
    ui.set_space_open(false);
    crate::i18n::set_language("en");
    ui.set_stage("ready".into());
    window.set_size(slint::PhysicalSize::new(1100,800));
    let feed: Vec<crate::MessageItem> = (1..=18).map(|id| {
        let outgoing = id % 2 == 0;
        crate::MessageItem {
            id, outgoing, sender_slot: true, show_sender_avatar: true, tail: true,
            sender: if outgoing { "Вы" } else { "Аня" }.into(),
            sender_color: theme.get_accent(), sender_avatar_color: theme.get_accent(),
            sender_initial: if outgoing { "В" } else { "А" }.into(),
            text: format!("{id} · Привет! Как насчёт картошки на ужин?").into(),
            time: "18:00".into(), ..Default::default()
        }
    }).collect();
    ui.set_messages(ModelRc::new(VecModel::from(feed)));
    theme.set_flat(true);
    ui.invoke_scroll_to_bottom();
    save(&window, 1100, 800, &dir.join("shot-feed.png"));
    ui.set_commands_allowed(true);
    ui.set_commands_open(true);
    ui.set_command_rows(ModelRc::new(VecModel::from(vec![crate::BotCommandRow {
        command: "/help@demo_bot".into(), description: "Список команд".into(), epoch: 1,
    }])));
    ui.set_keyboard_id(55);
    ui.set_keyboard_open(true);
    ui.set_keyboard_rows(ModelRc::new(VecModel::from(vec![crate::ButtonRow {
        items: ModelRc::new(VecModel::from(vec![crate::KeyButton {
            text: "Картошка дня".into(), ..Default::default()
        }])),
    }])));
    assert!(ui.get_keyboard_enabled() && ui.get_commands_enabled());
    save(&window, 1100, 800, &dir.join("shot-bot-tools.png"));
    ui.set_stage("locked".into());
    assert!(!ui.get_keyboard_enabled() && !ui.get_commands_enabled());
    ui.invoke_close_commands();
    ui.set_commands_allowed(false);
    ui.set_keyboard_id(0);
    ui.set_keyboard_open(false);
    ui.set_stage("ready".into());
    ui.set_menu_reactions(ModelRc::new(VecModel::from(
        "👍 ❤ 🔥 🤣 😱 😢 🙏 👎 🥰 👏 😁 🤔 🤯 🤬 🎉".split_whitespace().map(slint::SharedString::from).collect::<Vec<_>>()
    )));
    window.set_size(slint::PhysicalSize::new(640, 540));
    let opened = Rc::new(std::cell::Cell::new(false));
    let clicked = opened.clone();
    ui.on_open_schedule(move || clicked.set(true));
    ui.invoke_set_composer(Default::default());
    save(&window, 640, 540, &dir.join("shot-clock.png"));
    let position = slint::LogicalPosition::new(577.0, 512.0);
    let button = slint::platform::PointerEventButton::Left;
    window.dispatch_event(slint::platform::WindowEvent::PointerPressed { position, button });
    window.dispatch_event(slint::platform::WindowEvent::PointerReleased { position, button });
    assert!(opened.get());
    ui.invoke_set_composer("**Напомнить** о встрече".into());
    ui.set_poll_id(45);
    ui.set_poll_question("Когда встречаемся?".into());
    ui.set_poll_info("Анонимный опрос".into());
    ui.set_poll_editable(true);
    ui.set_poll_choices(ModelRc::new(VecModel::from(vec![
        crate::PollChoice { label: "Сегодня".into(), selected: false },
        crate::PollChoice { label: "В субботу".into(), selected: true },
    ])));
    ui.set_poll_selected(true);
    assert!(ui.get_poll_visible());
    save(&window, 640, 540, &dir.join("shot-poll.png"));
    crate::polls::clear(&ui);
    ui.set_streaming(true);
    assert!(ui.get_stream_ready());
    save(&window, 640, 540, &dir.join("shot-stream.png"));
    ui.set_streaming(false);
    ui.set_downloads_open(true);
    save(&window, 640, 540, &dir.join("shot-downloads.png"));
    ui.set_downloads_open(false);
    ui.set_schedule_draft(ui.get_composer_text());
    ui.set_schedule_uncertain(false);
    ui.set_schedule_date("2030-06-01 12:30".into());
    ui.set_schedule_rows(ModelRc::new(VecModel::from(vec![crate::ScheduledRow {
        id: 1, date: "2030-06-01 09:30".into(), preview: "Встреча в кафе".into(),
    }])));
    ui.set_schedule_open(true);
    assert!(ui.get_schedule_visible());
    save(&window, 640, 540, &dir.join("shot-scheduled.png"));
    ui.set_stage("locked".into());
    assert!(!ui.get_schedule_visible());
    ui.set_schedule_open(false);
    ui.set_schedule_draft(Default::default());
    ui.set_schedule_uncertain(true);
    ui.set_schedule_rows(Default::default());
    ui.set_schedule_date(Default::default());
    ui.invoke_set_composer(Default::default());
    ui.set_stage("ready".into());
    window.set_size(slint::PhysicalSize::new(1100, 800));
    ui.set_menu_x(500.0);
    ui.set_menu_y(360.0);
    ui.set_menu_open(true);
    ui.set_menu_expanded(true);
    save(&window, 1100, 800, &dir.join("shot-expanded.png"));
    ui.set_menu_open(false);
    ui.set_menu_expanded(false);
    ui.set_voice_id("11".into());
    ui.set_voice_name("Марина".into());
    ui.set_voice_status("Входящий звонок".into());
    ui.set_voice_incoming(true);
    assert!(ui.get_call_height() > 0.0);
    save(&window, 1100, 800, &dir.join("shot-ring.png"));
    ui.set_voice_incoming(false);
    ui.set_voice_status("Соединение установлено".into());
    ui.set_voice_time("01:05".into());
    save(&window, 1100, 800, &dir.join("shot-connected.png"));
    ui.set_stage("locked".into());
    assert_eq!(ui.get_call_height(), 0.0);
    ui.set_voice_time("".into());
    ui.set_voice_id("".into());
    ui.set_stage("ready".into());
    ui.set_chat_open(false);
    save(&window, 1100, 800, &dir.join("shot-empty.png"));
    ui.set_chat_open(true);
    theme.set_horizontal(true);
    ui.invoke_scroll_to_bottom();
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        ui.invoke_scroll_to_bottom();
        save(&window, 1100, 800, &dir.join("shot-side.png"));
    }
    assert!(ui.get_stick_bottom());
    let previous = ui.get_messages();
    ui.set_messages(ModelRc::new(VecModel::from(vec![crate::MessageItem {
        id: 91, text: "Long post\n".repeat(90).into(), multiline: true, ..Default::default()
    }])));
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        ui.invoke_scroll_to_bottom();
        save(&window, 1100, 800, &dir.join("shot-tall.png"));
    }
    assert!(ui.get_stick_bottom());
    window.dispatch_event(slint::platform::WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(520.0, 300.0), delta_x: 0.0, delta_y: -64.0,
    });
    assert!(!ui.get_stick_bottom(), "reading a tall card must pause auto-follow");
    ui.invoke_scroll_to_bottom();
    assert!(ui.get_stick_bottom());
    ui.set_messages(previous);
    let previous = ui.get_messages();
    ui.set_messages(ModelRc::new(VecModel::from(vec![crate::MessageItem {
        id: 42, is_poll: true, poll_question: "Когда встречаемся?".into(),
        poll_choices: ModelRc::new(VecModel::from(vec![
            crate::PollChoice { label: "75%  Сегодня".into(), selected: true },
            crate::PollChoice { label: "25%  Завтра".into(), selected: false },
        ])), ..Default::default()
    }])));
    let writable = ui.get_chat_can_post();
    ui.set_chat_can_post(true);
    let draft = ui.get_composer_text();
    ui.invoke_set_composer("Не отправлять".into());
    ui.set_phrases(ModelRc::new(VecModel::from((1..=24).map(|i| crate::QuickPhrase {
        name: format!("Ответ {i}").into(), text: format!("Спасибо, скоро буду! {i}").into(),
    }).collect::<Vec<_>>())));
    assert!(ui.get_phrases_visible());
    save(&window, 1100, 800, &dir.join("shot-inline-phrases.png"));
    ui.set_settings_page("phrases".into());
    ui.set_settings_open(true);
    assert!(!ui.get_phrases_visible());
    save(&window, 1100, 800, &dir.join("shot-settings-phrases.png"));
    ui.set_settings_open(false);
    ui.set_settings_page("main".into());
    ui.set_bar_mode("edit".into());
    assert!(!ui.get_phrases_visible());
    ui.set_bar_mode(Default::default());
    ui.set_schedule_open(true);
    assert!(!ui.get_phrases_visible());
    ui.set_schedule_open(false);
    assert_eq!(ui.get_composer_text(), "Не отправлять");
    ui.invoke_set_composer(draft);
    ui.set_streaming(true);
    assert!(!ui.get_phrases_visible());
    ui.set_streaming(false);
    assert!(ui.get_phrases_visible());
    crate::phrases::clear(&ui);
    assert!(!ui.get_phrases_visible());
    ui.set_chat_can_post(writable);
    ui.set_messages(previous);
    theme.set_horizontal(false);
    theme.set_rainbow(true);
    theme.set_chaos(true);
    theme.set_phase(40.0);
    save(&window, 1100, 800, &dir.join("shot-potato.png"));
    theme.set_chaos(false);
    theme.set_rainbow(false);
    theme.set_flat(false);
    ui.set_proxy_open(true);
    ui.set_proxy_enabled(true);
    for kind in ["socks5", "websocket"] {
        ui.set_proxy_kind(kind.into());
        save(&window, 1100, 800, &dir.join(format!("shot-proxy-{kind}.png")));
    }
    // A newer version: the badge, then "О программе" while downloading.
    ui.set_proxy_open(false);
    ui.set_update_version("0.3.1".into());
    save(&window, 1100, 800, &dir.join("shot-update-badge.png"));
    ui.set_version("0.3.0".into());
    ui.set_update_busy(true);
    ui.set_update_progress(0.4);
    ui.set_update_status("Скачивание… 2,8 МБ из 7,1 МБ".into());
    ui.set_settings_page("about".into());
    ui.set_settings_open(true);
    save(&window, 1100, 800, &dir.join("shot-update-about.png"));
    // "Код-пароль", off and on.
    ui.set_settings_page("passcode".into());
    ui.set_auto_lock_text("через 1 ч".into());
    for on in [false, true] {
        ui.set_passcode_on(on);
        save(&window, 1100, 800, &dir.join(format!("shot-passcode-{on}.png")));
    }
    // The lock screen.
    ui.set_settings_open(false);
    ui.set_stage("locked".into());
    ui.set_error("Неверный код-пароль".into());
    save(&window, 1100, 800, &dir.join("shot-locked.png"));

    // Sign-in: the code step, the QR step.
    ui.set_stage("code".into());
    ui.set_code_hint("The code was sent to the Telegram app on your other device (+380 67 123 45 67): look in the chat with Telegram.".into());
    ui.set_resend_text("Send the code by SMS (0:42)".into());
    save(&window, 1100, 800, &dir.join("shot-code.png"));
    let (path, size) = oxigram_core::login::qr_path("tg://login?token=AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA").unwrap();
    ui.set_qr_path(path.into());
    ui.set_qr_size(size);
    ui.set_stage("qr".into());
    save(&window, 1100, 800, &dir.join("shot-qr.png"));

    // Each language: the chat with the profile, the general settings, the
    // phone step with the country list.
    ui.set_error("".into());
    for code in ["en", "ru", "uk"] {
        crate::i18n::set_language(code);
        ui.set_stage("ready".into());
        ui.set_info_open(true);
        ui.set_info_badge(true);
        save(&window, 1100, 800, &dir.join(format!("shot-lang-{code}-chat.png")));
        ui.set_info_badge(false);
        if code == "ru" {
            window.set_size(slint::PhysicalSize::new(640, 480));
            ui.set_chat_open(true);
            ui.set_group_invite(true);
            ui.set_group_export(true);
            ui.set_group_edit(true);
            ui.set_group_permissions(true);
            ui.set_group_can_ban(true);
            ui.set_group_open(true);
            for tab in 0..3 {
                ui.set_group_tab(tab);
                save(&window, 640, 480, &dir.join(format!("shot-group-{tab}.png")));
            }
            ui.set_group_channel(true);
            ui.set_group_permissions(false);
            ui.set_group_creator(true);
            ui.set_group_public_edit(true);
            ui.set_group_signatures(true);
            ui.set_info_has_photo(true);
            ui.set_group_title("Картофельный канал".into());
            ui.set_group_handle("potatoes".into());
            save(&window, 640, 480, &dir.join("shot-channel-settings.png"));
            crate::group_admin::clear(&ui);
            assert!(!ui.get_group_open());
            window.set_size(slint::PhysicalSize::new(1100, 800));
        }
        ui.set_info_open(false);
        ui.set_saver_options(ModelRc::new(VecModel::from(look.options())));
        ui.set_settings_page("general".into());
        ui.set_settings_open(true);
        save(&window, 1100, 800, &dir.join(format!("shot-lang-{code}-settings.png")));
        theme.set_call_microphone(true);
        theme.set_custom_ring(true);
        ui.set_settings_page("notifications".into());
        save(&window, 1100, 800, &dir.join(format!("shot-lang-{code}-tones.png")));
        ui.set_settings_page("microphone".into());
        theme.set_microphones(ModelRc::new(VecModel::from(vec!["USB Audio".into(), "Headset".into()])));
        theme.set_microphone("Headset".into());
        save(&window, 1100, 800, &dir.join(format!("shot-lang-{code}-mic.png")));
        ui.set_settings_page("fun".into());
        save(&window, 1100, 800, &dir.join(format!("shot-lang-{code}-fun.png")));
        window.set_size(slint::PhysicalSize::new(640, 480));
        save(&window, 640, 480, &dir.join(format!("shot-lang-{code}-fun-compact.png")));
        window.set_size(slint::PhysicalSize::new(1100, 800));
        ui.set_settings_page("about".into());
        save(&window, 1100, 800, &dir.join(format!("shot-lang-{code}-updates.png")));
        ui.set_settings_page("main".into());
        save(&window, 1100, 800, &dir.join(format!("shot-lang-{code}-settings-main.png")));
        ui.set_settings_open(false);
        if code == "ru" {
            window.set_size(slint::PhysicalSize::new(640, 480));
            let opens = Rc::new(std::cell::Cell::new(0));
            let count = opens.clone();
            ui.on_farm_action(move |action| {
                assert_eq!(action, "open");
                count.set(count.get() + 1);
                crate::FarmView { ready: true, stage: 4, ..Default::default() }
            });
            ui.set_create_channel_open(true);
            save(&window, 640, 480, &dir.join("shot-new-channel.png"));
            ui.set_create_as_group(true);
            save(&window, 640, 480, &dir.join("shot-new-group.png"));
            ui.set_create_channel_open(false);
            ui.set_create_as_group(false);
            assert_eq!(opens.get(), 0);
            ui.invoke_start_joke("farm".into());
            save(&window, 640, 480, &dir.join("shot-potato-farm.png"));
            assert_eq!(opens.get(), 1);
            ui.invoke_clear_jokes();
            ui.invoke_start_joke("math".into());
            save(&window, 640, 480, &dir.join("shot-teacher.png"));
            ui.invoke_clear_jokes();
            window.set_size(slint::PhysicalSize::new(1100, 800));
        }
        ui.set_stage("phone".into());
        crate::phone::set_country(&ui, crate::countries::by_iso("UA"));
        save(&window, 1100, 800, &dir.join(format!("shot-lang-{code}-phone.png")));
        let items: Vec<crate::CountryItem> = crate::countries::all()
            .iter()
            .take(12)
            .map(|c| crate::CountryItem {
                flag: crate::countries::flag(c.iso).into(),
                name: oxigram_core::i18n::tr(c.name).into(),
                dial: format!("+{}", c.dial).into(),
            })
            .collect();
        ui.set_country_items(ModelRc::new(VecModel::from(items)));
        ui.set_country_open(true);
        save(&window, 1100, 800, &dir.join(format!("shot-lang-{code}-countries.png")));
        ui.set_country_open(false);
    }
}
