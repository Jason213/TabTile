//! 设置程序的语言选项、运行中切换及翻译目录完整性。

use super::*;
use i_slint_compiler::parser::{SyntaxKind, parse_file, syntax_nodes};
use tabtile_core::config::Language;
use tabtile_core::i18n::Lang;

/// 创建设置窗口，并把界面固定为源语言中文。
///
/// Slint 在创建第一个组件时会按系统语言自动选用随程序打包的译文，英文系统上（如 GitHub Actions 的运行机）
/// 界面会变成英文，而测试按中文可访问名称查找控件。正式程序启动时也会用 `select_language` 覆盖自动选择，
/// 这里保持同样的做法，使测试结果不随运行环境的系统语言变化。
fn zh_window() -> AppWindow {
    let ui = new_window().unwrap();
    select_language(Lang::Zh).unwrap();
    ui
}

/// 设置窗口初始化时把最新发布页地址传给关于页。
#[test]
fn about_page_uses_latest_release_url() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = new_window().unwrap();
    assert_eq!(
        ui.get_releases_url().as_str(),
        tabtile_core::app_info::releases_url()
    );
}

/// 关于页的开源地址取自应用信息里唯一的仓库地址。
#[test]
fn about_page_uses_repo_url() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = new_window().unwrap();
    assert_eq!(ui.get_repo_url().as_str(), tabtile_core::app_info::REPO_URL);
}

/// 英文译文随程序打包，且能按语言名选中；翻译文件名须与包名一致，否则界面会退回中文。
#[test]
fn bundled_english_translation_available() {
    i_slint_backend_testing::init_no_event_loop();
    let _ui = zh_window();
    let r = slint::select_bundled_translation("en");
    assert!(r.is_ok(), "{r:?}");
}

/// 通用页的三个序号与持久化的三个偏好一一对应。
#[test]
fn language_option_maps_to_config() {
    for (i, pref) in [Language::System, Language::ZhHans, Language::En]
        .into_iter()
        .enumerate()
    {
        assert_eq!(language_option(i as i32), Some(pref));
        assert_eq!(language_index(pref), i as i32);
    }
}

/// 逐个语法节点检查源文字、组件上下文和译文，忽略注释与图片等非文字资源。
#[test]
fn po_covers_all_tr_strings() {
    let po = rspolib::pofile("lang/en/LC_MESSAGES/tabtile-settings.po").unwrap();
    let cjk = |s: &str| {
        s.chars().any(|c| {
            matches!(c,
        '\u{2e80}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}' | '\u{f900}'..='\u{faff}'
        | '\u{ff00}'..='\u{ffef}' | '\u{20000}'..='\u{323af}')
        })
    };
    for file in std::fs::read_dir("ui").unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_none_or(|s| s != "slint") {
            continue;
        }
        let mut diagnostics = Default::default();
        let doc = parse_file(&path, &mut diagnostics).unwrap();
        assert!(!diagnostics.has_errors(), "{}", path.display());
        for node in doc.descendants() {
            if node.kind() == SyntaxKind::AtTr {
                let tr = syntax_nodes::AtTr::from(node.clone());
                let string = |n: &i_slint_compiler::parser::SyntaxNode| {
                    i_slint_compiler::literals::unescape_string(
                        &n.child_text(SyntaxKind::StringLiteral).unwrap(),
                    )
                    .unwrap()
                };
                let context = tr.TrContext().map(|n| string(&n)).or_else(|| {
                    std::iter::successors(node.parent(), |n| n.parent())
                        .find_map(syntax_nodes::Component::new)?
                        .DeclaredIdentifier()
                        .child_text(SyntaxKind::Identifier)
                        .map(|s| i_slint_compiler::parser::normalize_identifier(&s))
                });
                let id = string(&node);
                let value = po
                    .entries
                    .iter()
                    .find(|e| {
                        !e.obsolete
                            && !e.fuzzy()
                            && e.msgctxt.as_deref() == context.as_deref()
                            && e.msgid == id.as_str()
                    })
                    .and_then(|e| e.msgstr.as_deref())
                    .unwrap_or("");
                assert!(
                    !value.trim().is_empty() && !cjk(value),
                    "{context:?} {id}: {value:?}"
                );
            } else if !matches!(node.kind(), SyntaxKind::TrContext | SyntaxKind::TrPlural) {
                for token in node
                    .children_with_tokens()
                    .filter_map(|t| t.into_token())
                    .filter(|t| t.kind() == SyntaxKind::StringLiteral)
                {
                    let raw = token.text();
                    assert!(
                        raw == "\"简体中文\"" || !cjk(raw),
                        "{}: {raw}",
                        path.display()
                    );
                }
            }
        }
    }
}

/// 真实的状态处理与界面属性共用同一个窗口。图标模型必须保留，错误提示在下次操作前保留原文。
#[test]
fn language_switch_updates_rust_texts() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-language-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    let _peer = listener.accept().unwrap();
    let mut app = App::new(&ui, conn, Lang::Zh);
    app.on_msg(ServerMsg::Hello {
        protocol: tabtile_ipc::PROTOCOL,
    });
    let icons = ModelRc::new(VecModel::from(vec![slint::Image::default(); 3]));
    ui.set_sample_icons(icons.clone());
    let mut state = tabtile_ipc::State {
        lang: Lang::Zh,
        config: tabtile_core::config::to_value(&Config::default()),
        conflicts: vec![],
        paused: false,
        accessibility: Some(true),
        screen_capture: Some(false),
        login_item: LoginState::Off,
        version: String::new(),
        config_path: String::new(),
        app_names: Default::default(),
        config_notice: None,
        update: Default::default(),
        displays: Vec::new(),
        hyper: Default::default(),
        #[cfg(target_os = "macos")]
        function_key_notice: None,
    };
    app.on_msg(ServerMsg::State {
        ack: None,
        state: Box::new(state.clone()),
    });
    assert_eq!(ui.get_binding_rows().row_data(0).unwrap().label, "左半");
    assert_eq!(ui.get_status(), "修改即时生效");
    #[cfg(target_os = "macos")]
    {
        use i_slint_backend_testing::ElementHandle;
        ui.set_page(10);
        ui.show().unwrap();
        let message = "F4 与已有映射冲突";
        state.function_key_notice = Some(message.into());
        app.on_msg(ServerMsg::State {
            ack: None,
            state: Box::new(state.clone()),
        });
        assert!(
            ElementHandle::find_by_accessible_label(&ui, message)
                .next()
                .is_some()
        );
        state.function_key_notice = None;
        app.on_msg(ServerMsg::State {
            ack: None,
            state: Box::new(state.clone()),
        });
        assert!(
            ElementHandle::find_by_accessible_label(&ui, message)
                .next()
                .is_none()
        );
        ui.set_page(0);
    }
    app.model.on_error("原有错误".into());
    state.lang = Lang::En;
    app.on_msg(ServerMsg::State {
        ack: None,
        state: Box::new(state),
    });
    assert_eq!(
        ui.get_binding_rows().row_data(0).unwrap().label,
        "Left Half"
    );
    assert_eq!(ui.get_accessibility_status(), "Granted");
    assert_eq!(ui.get_sample_titles().row_data(1).unwrap(), "Meeting Notes");
    assert_eq!(
        ui.get_sample_names().row_data(1).unwrap(),
        if cfg!(windows) { "Notepad" } else { "Notes" }
    );
    assert_eq!(ui.get_status(), "原有错误");
    assert!(ui.get_sample_icons() == icons);
    for (requested, expected) in [
        (Some(SettingsPage::Welcome), 9),
        (None, 9),
        (Some(SettingsPage::About), 2),
    ] {
        app.on_msg(ServerMsg::Raise { page: requested });
        assert_eq!(ui.get_page(), expected);
    }
}

/// 在同一组件检查未授权、已授权和 Windows 欢迎页的真实按钮绑定。
#[test]
fn welcome_buttons_follow_platform_and_permission() {
    use i_slint_backend_testing::ElementRoot;
    use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
    use i_slint_core::items::ItemRc;
    use std::ops::ControlFlow;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    select_language(Lang::En).unwrap();
    ui.set_ready(true);
    ui.set_page(9);
    ui.set_mac(true);
    ui.show().unwrap();
    let button = |label: &str| {
        ItemRc::new_root(ui.item_tree()).visit_descendants(|item| {
            if item.is_visible()
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .as_deref()
                    == Some(label)
            {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
    };
    let closed = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed = closed.clone();
    ui.on_quit(move || observed.set(true));
    button("Later")
        .unwrap()
        .accessible_action(&AccessibilityAction::Default);
    assert!(closed.replace(false));
    assert!(button("Later").is_some());
    let opened = std::rc::Rc::new(std::cell::Cell::new(-1));
    let observed = opened.clone();
    ui.on_open_permission(move |which| observed.set(which));
    button("Open System Settings")
        .unwrap()
        .accessible_action(&AccessibilityAction::Default);
    assert_eq!(opened.get(), 0);
    ui.set_accessibility_granted(true);
    assert!(button("Later").is_none());
    button("Done")
        .unwrap()
        .accessible_action(&AccessibilityAction::Default);
    assert!(closed.get());
    ui.set_mac(false);
    closed.set(false);
    button("Got it")
        .unwrap()
        .accessible_action(&AccessibilityAction::Default);
    assert!(closed.get());
    button("Open Settings")
        .unwrap()
        .accessible_action(&AccessibilityAction::Default);
    assert_eq!(ui.get_page(), 3);
}

/// 常驻进程的状态填好切换器套名与键帽、侧栏的已设置数、暂停与屏幕录制授权。
#[test]
fn server_state_fills_tabs_and_sidebar() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-sidebar-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    let _peer = listener.accept().unwrap();
    let mut app = App::new(&ui, conn, Lang::Zh);
    app.on_msg(ServerMsg::Hello {
        protocol: tabtile_ipc::PROTOCOL,
    });
    let mut state = tabtile_ipc::State {
        lang: Lang::Zh,
        config: tabtile_core::config::to_value(&Config::default()),
        conflicts: vec![],
        paused: false,
        accessibility: Some(true),
        screen_capture: Some(true),
        login_item: LoginState::Off,
        version: String::new(),
        config_path: String::new(),
        app_names: Default::default(),
        config_notice: None,
        update: Default::default(),
        displays: Vec::new(),
        hyper: Default::default(),
        #[cfg(target_os = "macos")]
        function_key_notice: None,
    };
    app.on_msg(ServerMsg::State {
        ack: None,
        state: Box::new(state.clone()),
    });
    let tab = ui.get_switcher_tabs().row_data(0).unwrap();
    assert_eq!(tab.title, "第 1 套");
    let keys: Vec<String> = tab.keys.iter().map(|k| k.to_string()).collect();
    assert_eq!(
        keys,
        if cfg!(windows) {
            ["Win", "Tab"]
        } else {
            ["⌘", "Tab"]
        }
    );
    assert_eq!(ui.get_layout_bound(), if cfg!(windows) { 20 } else { 16 });
    assert!(!ui.get_paused());
    assert!(ui.get_capture_granted());
    state.paused = true;
    state.screen_capture = Some(false);
    app.on_msg(ServerMsg::State {
        ack: None,
        state: Box::new(state),
    });
    assert!(ui.get_paused());
    assert!(!ui.get_capture_granted());
}

/// 找到可访问角色为标签页（侧栏导航项）且名称为 `label` 的元素。
fn nav_item(ui: &AppWindow, label: &str) -> i_slint_backend_testing::ElementHandle {
    i_slint_backend_testing::ElementHandle::find_by_accessible_label(ui, label)
        .find(|e| e.accessible_role() == Some(i_slint_core::items::AccessibleRole::Tab))
        .unwrap()
}

/// 平时不显示状态文字；出错时底部浮出提示条，可以关闭。
#[test]
fn error_bar_only_when_status_error() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(0);
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "修改即时生效").count(),
        0
    );
    ui.set_status("保存失败".into());
    ui.set_status_error(true);
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "保存失败").count(),
        1
    );
    let dismissed = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed = dismissed.clone();
    ui.on_status_dismissed(move || observed.set(true));
    ElementHandle::find_by_accessible_label(&ui, "关闭提示")
        .next()
        .unwrap()
        .invoke_accessible_default_action();
    assert!(dismissed.get());
}

/// 暂停横幅与错误提示条可以同时出现。
#[test]
fn banner_and_error_bar_coexist() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(0);
    ui.set_banner("TabTile 已暂停".into());
    ui.set_status("保存失败".into());
    ui.set_status_error(true);
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "TabTile 已暂停").count(),
        1
    );
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "保存失败").count(),
        1
    );
}

/// 侧栏导航项可以经辅助功能切换页面。
#[test]
fn nav_items_switch_pages() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(0);
    nav_item(&ui, "布局快捷键").invoke_accessible_default_action();
    assert_eq!(ui.get_page(), 3);
}

/// 显示器页的测试数据：n 块显示器（横排）与 n 行，`bound` 为已录快捷键的行号。
fn show_displays(ui: &AppWindow, n: usize, bound: Option<usize>) {
    let boxes: Vec<DisplayBox> = (0..n)
        .map(|i| DisplayBox {
            x: i as f32 * 0.34,
            y: 0.0,
            w: 0.33,
            h: 0.2,
            number: i as i32 + 1,
            primary: i == 0,
        })
        .collect();
    let rows: Vec<DisplayRow> = (0..n)
        .map(|i| DisplayRow {
            label: format!("移到第 {} 块显示器", i + 1).into(),
            key: if bound == Some(i) {
                "⌃⌥2"
            } else {
                "未设置"
            }
            .into(),
            keys: ModelRc::new(VecModel::from(if bound == Some(i) {
                vec![slint::SharedString::from("⌃"), "⌥".into(), "2".into()]
            } else {
                Vec::new()
            })),
            bound: bound == Some(i),
            connected: true,
            ..Default::default()
        })
        .collect();
    ui.set_display_boxes(ModelRc::new(VecModel::from(boxes)));
    ui.set_display_rows(ModelRc::new(VecModel::from(rows)));
    ui.set_display_extent_w(1.0);
    ui.set_display_extent_h(0.2);
    ui.set_ready(true);
    ui.set_page(5);
    ui.show().unwrap();
    slint::platform::update_timers_and_animations();
}

/// 显示器页顶部列出“移到下一块/上一块显示器”，录制与清除回调带回 0（下一块）与 1（上一块）。
#[test]
fn displays_page_lists_adjacent_rows() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let recorded: Calls = Default::default();
    let cleared: Calls = Default::default();
    let (r, c) = (recorded.clone(), cleared.clone());
    ui.on_display_adjacent_record(move |i| r.borrow_mut().push(i));
    ui.on_display_adjacent_clear(move |i| c.borrow_mut().push(i));
    let row = |label: &str, bound: bool| DisplayRow {
        label: label.into(),
        key: if bound { "⌃⌥⌘→" } else { "未设置" }.into(),
        keys: ModelRc::new(VecModel::from(if bound {
            vec![
                slint::SharedString::from("⌃"),
                "⌥".into(),
                "⌘".into(),
                "→".into(),
            ]
        } else {
            Vec::new()
        })),
        bound,
        connected: true,
        ..Default::default()
    };
    ui.set_display_adjacent_rows(ModelRc::new(VecModel::from(vec![
        row("移到下一块显示器", true),
        row("移到上一块显示器", false),
    ])));
    show_displays(&ui, 2, None);
    ElementHandle::find_by_accessible_label(&ui, "移到上一块显示器 未设置")
        .next()
        .unwrap()
        .invoke_accessible_default_action();
    // 相邻组在“第 N 块”各行之上，按页面顺序第一个“清除”属于“移到下一块显示器”。
    ElementHandle::find_by_accessible_label(&ui, "清除")
        .next()
        .unwrap()
        .invoke_accessible_default_action();
    assert_eq!(*recorded.borrow(), [1]);
    assert_eq!(*cleared.borrow(), [0]);
}

/// 显示器页：每块显示器一个编号框、一行快捷键；只有一块屏时出现“连接两块及以上显示器时才用得上”。
#[test]
fn displays_page_rows_and_hint() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    show_displays(&ui, 3, None);
    // 主屏（第 1 块）的方框向读屏软件报出“主屏”，其余只报编号。
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "显示器 1，主屏").count(),
        1
    );
    for n in 2..=3 {
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, &format!("显示器 {n}")).count(),
            1,
            "编号框 {n}"
        );
    }
    for n in 1..=3 {
        assert!(
            ElementHandle::find_by_accessible_label(&ui, &format!("移到第 {n} 块显示器"))
                .next()
                .is_some(),
            "第 {n} 行"
        );
    }
    let hint = "连接两块及以上显示器时才用得上";
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, hint).count(),
        0
    );
    show_displays(&ui, 1, None);
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, hint).count(),
        1
    );
}

/// 显示器行的录制与清除回调带回行号。
#[test]
fn display_row_record_and_clear() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let recorded: Calls = Default::default();
    let cleared: Calls = Default::default();
    let (r, c) = (recorded.clone(), cleared.clone());
    ui.on_display_record(move |i| r.borrow_mut().push(i));
    ui.on_display_clear(move |i| c.borrow_mut().push(i));
    show_displays(&ui, 3, Some(1));
    ElementHandle::find_by_accessible_label(&ui, "移到第 3 块显示器 未设置")
        .next()
        .unwrap()
        .invoke_accessible_default_action();
    // 每个录制框都有“清除”（未绑定时不显示也不响应），按行序取第 2 行的。
    ElementHandle::find_by_accessible_label(&ui, "清除")
        .nth(1)
        .unwrap()
        .invoke_accessible_default_action();
    assert_eq!(*recorded.borrow(), [2]);
    assert_eq!(*cleared.borrow(), [1]);
}

/// 显示器页每秒轮询会让常驻程序再推一次状态：刷新后，已点过的录制框仍保有焦点，按 Delete 仍清除该行。
#[test]
fn display_rows_keep_focus_across_poll() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-display-poll-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    let _peer = listener.accept().unwrap();
    let mut app = App::new(&ui, conn, Lang::Zh);
    app.on_msg(ServerMsg::Hello {
        protocol: tabtile_ipc::PROTOCOL,
    });
    let cfg = Config {
        display_shortcuts: vec![None, Some("ctrl+alt+2".parse().unwrap())],
        ..Config::default()
    };
    let display = |x| tabtile_ipc::DisplayInfo {
        frame: tabtile_core::geometry::Rect {
            x,
            y: 0,
            w: 1000,
            h: 800,
        },
        primary: x == 0,
    };
    let state = tabtile_ipc::State {
        lang: Lang::Zh,
        config: tabtile_core::config::to_value(&cfg),
        conflicts: vec![],
        paused: false,
        accessibility: Some(true),
        screen_capture: Some(true),
        login_item: LoginState::Off,
        version: String::new(),
        config_path: String::new(),
        app_names: Default::default(),
        config_notice: None,
        update: Default::default(),
        displays: vec![display(0), display(1000), display(2000)],
        hyper: Default::default(),
        #[cfg(target_os = "macos")]
        function_key_notice: None,
    };
    app.on_msg(ServerMsg::State {
        ack: None,
        state: Box::new(state.clone()),
    });
    let recorded: Calls = Default::default();
    let cleared: Calls = Default::default();
    let (r, c) = (recorded.clone(), cleared.clone());
    ui.on_display_record(move |i| r.borrow_mut().push(i));
    ui.on_display_clear(move |i| c.borrow_mut().push(i));
    ui.set_page(5);
    ui.show().unwrap();
    let label = if cfg!(windows) {
        "移到第 2 块显示器 Ctrl+Alt+2"
    } else {
        "移到第 2 块显示器 ⌃⌥2"
    };
    let field = ElementHandle::find_by_accessible_label(&ui, label)
        .next()
        .unwrap();
    field.mock_single_click(slint::platform::PointerEventButton::Left);
    assert_eq!(*recorded.borrow(), [1]);
    app.on_msg(ServerMsg::State {
        ack: None,
        state: Box::new(state),
    });
    press_key(&ui, slint::platform::Key::Delete);
    assert_eq!(*cleared.borrow(), [1]);
}

/// 侧栏“显示器”旁的数字与其他导航项一样是配置数量：显示器页上已录快捷键的行数（含下一块、上一块），与当前连接几块屏无关。
#[test]
fn sidebar_display_count_is_recorded_shortcuts() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-display-count-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    let _peer = listener.accept().unwrap();
    let mut app = App::new(&ui, conn, Lang::Zh);
    app.on_msg(ServerMsg::Hello {
        protocol: tabtile_ipc::PROTOCOL,
    });
    let mut cfg = Config {
        display_shortcuts: vec![
            Some("ctrl+alt+1".parse().unwrap()),
            None,
            Some("ctrl+alt+3".parse().unwrap()),
        ],
        ..Config::default()
    };
    cfg.bindings.insert(Action::PreviousDisplay, None);
    app.on_msg(ServerMsg::State {
        ack: None,
        state: Box::new(tabtile_ipc::State {
            lang: Lang::Zh,
            config: tabtile_core::config::to_value(&cfg),
            conflicts: vec![],
            paused: false,
            accessibility: Some(true),
            screen_capture: Some(true),
            login_item: LoginState::Off,
            version: String::new(),
            config_path: String::new(),
            app_names: Default::default(),
            config_notice: None,
            update: Default::default(),
            hyper: Default::default(),
            #[cfg(target_os = "macos")]
            function_key_notice: None,
            displays: vec![tabtile_ipc::DisplayInfo {
                frame: tabtile_core::geometry::Rect {
                    x: 0,
                    y: 0,
                    w: 1000,
                    h: 800,
                },
                primary: true,
            }],
        }),
    });
    // 已录的第 N 块 2 个，加上默认绑定里仍保留的“移到下一块显示器”。
    assert_eq!(ui.get_display_count(), 3);
}

/// 进入显示器页时请常驻程序在各屏显示编号，离开时隐藏；停在该页期间每秒的状态刷新不重复发送。
#[test]
fn display_page_toggles_numbers() {
    use std::time::Duration;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-numbers-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    let (_tx, mut rx) = listener.accept().unwrap();
    // 对端收到的消息转到通道里，按超时读取，发漏时测试失败而不是卡住。
    let (msgs_tx, msgs) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(Some(m)) = rx.recv::<ClientMsg>() {
            if msgs_tx.send(m).is_err() {
                break;
            }
        }
    });
    let next_numbers = || loop {
        match msgs.recv_timeout(Duration::from_secs(2)) {
            Ok(ClientMsg::ShowDisplayNumbers { on }) => return Some(on),
            Ok(_) => {}
            Err(_) => return None,
        }
    };
    let app = std::rc::Rc::new(std::cell::RefCell::new(App::new(&ui, conn, Lang::Zh)));
    app.borrow_mut().on_msg(ServerMsg::Hello {
        protocol: tabtile_ipc::PROTOCOL,
    });
    let state = tabtile_ipc::State {
        lang: Lang::Zh,
        config: tabtile_core::config::to_value(&Config::default()),
        conflicts: vec![],
        paused: false,
        accessibility: Some(true),
        screen_capture: Some(true),
        login_item: LoginState::Off,
        version: String::new(),
        config_path: String::new(),
        app_names: Default::default(),
        config_notice: None,
        update: Default::default(),
        displays: Vec::new(),
        hyper: Default::default(),
        #[cfg(target_os = "macos")]
        function_key_notice: None,
    };
    app.borrow_mut().on_msg(ServerMsg::State {
        ack: None,
        state: Box::new(state.clone()),
    });
    let a = app.clone();
    ui.on_page_changed(move |_| a.borrow_mut().sync_page());
    ui.show().unwrap();
    ui.set_page(5);
    slint::platform::update_timers_and_animations();
    assert_eq!(next_numbers(), Some(true));
    for _ in 0..2 {
        app.borrow_mut().on_msg(ServerMsg::State {
            ack: None,
            state: Box::new(state.clone()),
        });
        slint::platform::update_timers_and_animations();
    }
    ui.set_page(6);
    slint::platform::update_timers_and_animations();
    // 刷新期间没有多发：下一条编号消息就是离开时的隐藏。
    assert_eq!(next_numbers(), Some(false));
}

/// 首次启动时常驻程序发 Raise 切到引导页：切页发生在处理消息的 `with_app` 里，页面变化回调不能在其中重入
/// `with_app`（重入会重复借用 `APP` 而崩溃）。按正式接线注册回调后处理 Raise，不崩溃且页面停在引导页。
#[test]
fn raise_to_welcome_does_not_reenter_app() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-raise-welcome-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    let _peer = listener.accept().unwrap();
    APP.with_borrow_mut(|a| *a = Some(App::new(&ui, conn, Lang::Zh)));
    on_page_changed(&ui);
    with_app(|a| {
        a.on_msg(ServerMsg::Hello {
            protocol: tabtile_ipc::PROTOCOL,
        })
    });
    with_app(|a| {
        a.on_msg(ServerMsg::Raise {
            page: Some(SettingsPage::Welcome),
        })
    });
    slint::platform::update_timers_and_animations();
    assert_eq!(ui.get_page(), 9);
    APP.with_borrow_mut(|a| *a = None);
}

/// 显示器页相邻组的行号到目标：与生成这两行的 `adjacent_rows` 同一来源，0 为下一块、1 为上一块，越界为空。
#[test]
fn adjacent_targets_follow_rows() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-adjacent-target-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    let _peer = listener.accept().unwrap();
    let app = App::new(&ui, conn, Lang::Zh);
    assert_eq!(
        app.adjacent_target(0),
        Some(BindingTarget::Action(Action::NextDisplay))
    );
    assert_eq!(
        app.adjacent_target(1),
        Some(BindingTarget::Action(Action::PreviousDisplay))
    );
    assert_eq!(app.adjacent_target(2), None);
    assert_eq!(app.adjacent_target(-1), None);
}

/// 按正式接线（页面变化回调经计时器推迟到下一轮）切到显示器页：对端收到显示编号的请求。
#[test]
fn page_wiring_sends_show_numbers() {
    use std::time::Duration;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-page-wiring-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    let (_tx, mut rx) = listener.accept().unwrap();
    let (msgs_tx, msgs) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(Some(m)) = rx.recv::<ClientMsg>() {
            if msgs_tx.send(m).is_err() {
                break;
            }
        }
    });
    APP.with_borrow_mut(|a| *a = Some(App::new(&ui, conn, Lang::Zh)));
    on_page_changed(&ui);
    with_app(|a| {
        a.on_msg(ServerMsg::Hello {
            protocol: tabtile_ipc::PROTOCOL,
        })
    });
    ui.show().unwrap();
    ui.set_page(5);
    slint::platform::update_timers_and_animations();
    slint::platform::update_timers_and_animations();
    let shown = loop {
        match msgs.recv_timeout(Duration::from_secs(2)) {
            Ok(ClientMsg::ShowDisplayNumbers { on }) => break Some(on),
            Ok(_) => {}
            Err(_) => break None,
        }
    };
    APP.with_borrow_mut(|a| *a = None);
    assert_eq!(shown, Some(true));
}

/// 进入显示器页时除了请常驻程序显示编号，还立即取一次状态：示意图不必等下一秒的轮询（期间可能拔插过显示器）。
#[test]
fn entering_displays_page_fetches_state_now() {
    use std::time::Duration;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-enter-displays-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    let (_tx, mut rx) = listener.accept().unwrap();
    let (msgs_tx, msgs) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(Some(m)) = rx.recv::<ClientMsg>() {
            if msgs_tx.send(m).is_err() {
                break;
            }
        }
    });
    let app = std::rc::Rc::new(std::cell::RefCell::new(App::new(&ui, conn, Lang::Zh)));
    app.borrow_mut().on_msg(ServerMsg::Hello {
        protocol: tabtile_ipc::PROTOCOL,
    });
    // 丢掉握手阶段已发出的消息，只看切页之后的。
    while msgs.recv_timeout(Duration::from_millis(300)).is_ok() {}
    ui.set_page(5);
    app.borrow_mut().sync_page();
    let mut after = Vec::new();
    while let Ok(m) = msgs.recv_timeout(Duration::from_millis(500)) {
        after.push(m);
    }
    assert!(
        matches!(
            after.as_slice(),
            [
                ClientMsg::ShowDisplayNumbers { on: true },
                ClientMsg::GetState
            ]
        ),
        "{after:?}"
    );
}

/// 各页共用右侧滚动区：从滚到深处的布局快捷键页切到显示器页，新页面从页首显示，而不是停在旧位置（内容整页落在视口外）。
#[test]
fn switching_page_scrolls_to_top() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    show_category_rows(&ui);
    ui.set_content_scroll(-800.0);
    slint::platform::update_timers_and_animations();
    assert!(ui.get_content_scroll() < 0.0);
    ui.set_page(5);
    slint::platform::update_timers_and_animations();
    assert_eq!(ui.get_content_scroll(), 0.0);
}

/// 设置程序连上一个已运行的常驻程序、握手与首份状态较慢时，用户可能先点进显示器页：握手完成后按当前页补发显示编号。
#[test]
fn numbers_follow_page_chosen_before_handshake() {
    use std::time::Duration;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-numbers-before-hello-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    let (_tx, mut rx) = listener.accept().unwrap();
    let (msgs_tx, msgs) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(Some(m)) = rx.recv::<ClientMsg>() {
            if msgs_tx.send(m).is_err() {
                break;
            }
        }
    });
    APP.with_borrow_mut(|a| *a = Some(App::new(&ui, conn, Lang::Zh)));
    on_page_changed(&ui);
    ui.show().unwrap();
    ui.set_page(5);
    slint::platform::update_timers_and_animations();
    slint::platform::update_timers_and_animations();
    with_app(|a| {
        a.on_msg(ServerMsg::Hello {
            protocol: tabtile_ipc::PROTOCOL,
        })
    });
    slint::platform::update_timers_and_animations();
    let shown = loop {
        match msgs.recv_timeout(Duration::from_secs(2)) {
            Ok(ClientMsg::ShowDisplayNumbers { on }) => break Some(on),
            Ok(_) => {}
            Err(_) => break None,
        }
    };
    APP.with_borrow_mut(|a| *a = None);
    assert_eq!(shown, Some(true));
}

/// 推迟处理的页面回调按执行时的当前页同步：同一时刻先后进出显示器页（计时器可能后进先出），停在别的页时不残留编号。
#[test]
fn stale_page_callbacks_do_not_leave_numbers() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-stale-page-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    let _peer = listener.accept().unwrap();
    APP.with_borrow_mut(|a| *a = Some(App::new(&ui, conn, Lang::Zh)));
    on_page_changed(&ui);
    with_app(|a| {
        a.on_msg(ServerMsg::Hello {
            protocol: tabtile_ipc::PROTOCOL,
        })
    });
    ui.show().unwrap();
    ui.set_page(6);
    slint::platform::update_timers_and_animations();
    ui.invoke_page_changed(5);
    ui.invoke_page_changed(6);
    slint::platform::update_timers_and_animations();
    slint::platform::update_timers_and_animations();
    let on = APP.with_borrow(|a| a.as_ref().is_some_and(|a| a.numbers_on));
    APP.with_borrow_mut(|a| *a = None);
    assert!(!on);
}

/// 录制中切到别的页：录制框已不可见，取消这次录制，下一次组合键不会悄悄写进离开的页的设置。
#[test]
fn leaving_page_cancels_recording() {
    use std::time::Duration;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-leave-recording-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    let (_tx, mut rx) = listener.accept().unwrap();
    let (msgs_tx, msgs) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(Some(m)) = rx.recv::<ClientMsg>() {
            if msgs_tx.send(m).is_err() {
                break;
            }
        }
    });
    APP.with_borrow_mut(|a| *a = Some(App::new(&ui, conn, Lang::Zh)));
    on_page_changed(&ui);
    with_app(|a| {
        a.on_msg(ServerMsg::Hello {
            protocol: tabtile_ipc::PROTOCOL,
        })
    });
    ui.show().unwrap();
    ui.set_page(5);
    slint::platform::update_timers_and_animations();
    with_app(|a| a.record(BindingTarget::Display(1)));
    ui.set_page(0);
    slint::platform::update_timers_and_animations();
    slint::platform::update_timers_and_animations();
    let mut cancelled = false;
    while let Ok(m) = msgs.recv_timeout(Duration::from_millis(500)) {
        cancelled |= matches!(m, ClientMsg::CancelRecord);
    }
    APP.with_borrow_mut(|a| *a = None);
    assert!(cancelled);
}

/// 刚切到显示器页、页面回调还没执行就在新页开始录制：这次录制属于当前页，推迟执行的页面回调不能取消它。
#[test]
fn recording_started_right_after_entering_page_survives() {
    use std::time::Duration;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-fast-record-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    let (_tx, mut rx) = listener.accept().unwrap();
    let (msgs_tx, msgs) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(Some(m)) = rx.recv::<ClientMsg>() {
            if msgs_tx.send(m).is_err() {
                break;
            }
        }
    });
    APP.with_borrow_mut(|a| *a = Some(App::new(&ui, conn, Lang::Zh)));
    on_page_changed(&ui);
    with_app(|a| {
        a.on_msg(ServerMsg::Hello {
            protocol: tabtile_ipc::PROTOCOL,
        })
    });
    ui.show().unwrap();
    ui.set_page(0);
    slint::platform::update_timers_and_animations();
    ui.set_page(5);
    with_app(|a| a.record(BindingTarget::Display(1)));
    slint::platform::update_timers_and_animations();
    slint::platform::update_timers_and_animations();
    let mut cancelled = false;
    while let Ok(m) = msgs.recv_timeout(Duration::from_millis(500)) {
        cancelled |= matches!(m, ClientMsg::CancelRecord);
    }
    APP.with_borrow_mut(|a| *a = None);
    assert!(!cancelled);
}

/// 侧栏多了“显示器”一项后，窗口缩到最小高度 520 时，底部的“退出 TabTile”仍完整可见。
#[test]
fn sidebar_fits_min_window_height() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.window().set_size(slint::LogicalSize::new(920.0, 520.0));
    ui.set_ready(true);
    ui.set_page(0);
    ui.show().unwrap();
    let quit = nav_item(&ui, "退出 TabTile");
    let bottom = quit.absolute_position().y + quit.size().height;
    assert!(bottom <= 520.0, "退出项下沿 {bottom}");
}

#[test]
fn mac_sidebar_fits_min_window_height() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_mac(true);
    ui.set_unified_titlebar(true);
    ui.window().set_size(slint::LogicalSize::new(760., 590.));
    ui.set_ready(true);
    ui.set_page(10);
    ui.show().unwrap();
    let quit = nav_item(&ui, "退出 TabTile");
    let bottom = quit.absolute_position().y + quit.size().height;
    assert!(bottom <= 590., "退出项下沿 {bottom}");
    let find = |label: &str| {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .unwrap()
    };
    ui.set_function_recording(2);
    ui.set_waiting(true);
    for (lang, reset, save, prompt) in [
        (Lang::Zh, "重置表单", "保存规则", "按下组合键…（Esc 取消）"),
        (
            Lang::En,
            "Reset form",
            "Save rule",
            "Press shortcut… (Esc to cancel)",
        ),
    ] {
        select_language(lang).unwrap();
        let (reset, save, prompt) = (find(reset), find(save), find(prompt));
        assert_eq!(reset.accessible_enabled(), Some(false));
        assert!(reset.absolute_position().x + reset.size().width <= save.absolute_position().x);
        assert!(save.absolute_position().x + save.size().width <= 760.);
        assert!(
            prompt.size().width > 0. && prompt.absolute_position().x + prompt.size().width <= 760.
        );
    }
}

fn function_window() -> AppWindow {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_mac(true);
    ui.set_ready(true);
    ui.set_page(10);
    ui
}

#[cfg(target_os = "macos")]
#[test]
fn mac_function_recorders_keep_their_bounds() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::PointerEventButton;
    let ui = function_window();
    let weak = ui.as_weak();
    ui.on_record_function(move |field| {
        let ui = weak.unwrap();
        ui.set_function_recording(field);
        ui.set_waiting(field != 0);
    });
    ui.show().unwrap();
    for (lang, labels, prompt, manual, save) in [
        (
            Lang::Zh,
            ["触发键 未设置", "目标键 标准功能键"],
            "按下组合键…（Esc 取消）",
            "▸ 手动设置",
            "保存规则",
        ),
        (
            Lang::En,
            ["Input Unassigned", "Output Standard F key"],
            "Press shortcut… (Esc to cancel)",
            "▸ Manual setup",
            "Save rule",
        ),
    ] {
        select_language(lang).unwrap();
        let find = |label: &str| {
            ElementHandle::find_by_accessible_label(&ui, label)
                .next()
                .unwrap()
        };
        let fields = labels.map(find);
        let bounds = || {
            i_slint_backend_testing::mock_elapsed_time(Duration::ZERO);
            fields.each_ref().map(|f| (f.absolute_position(), f.size()))
        };
        for width in [760., 920.] {
            ui.window().set_size(slint::LogicalSize::new(width, 590.));
            let initial = bounds();
            let [(p, size), (q, other)] = initial;
            assert_eq!(size, slint::LogicalSize::new(180., 28.));
            assert_eq!(size, other);
            assert_eq!(p.x, q.x);
            assert!(p.y + size.height <= q.y && q.x + size.width <= width - 28.);
            let save_y = find(save).absolute_position().y;
            for (i, field) in fields.iter().enumerate() {
                field.mock_single_click(PointerEventButton::Left);
                assert_eq!(ui.get_function_recording(), i as i32 + 1);
                let hint = find(prompt);
                let pos = hint.absolute_position();
                let (origin, size) = initial[i];
                assert!(pos.x >= origin.x && pos.x + hint.size().width <= origin.x + size.width);
                assert!(pos.y >= origin.y && pos.y + hint.size().height <= origin.y + size.height);
                assert_eq!(fields[1 - i].accessible_enabled(), Some(false));
                assert_eq!(bounds(), initial);
                assert_eq!(find(save).absolute_position().y, save_y);
                // 与布局快捷键的行为一致，等待期间重复点击不能重入。
                field.mock_single_click(PointerEventButton::Left);
                assert_eq!(ui.get_function_recording(), i as i32 + 1);
                ui.set_function_recording(0);
                ui.set_waiting(false);
                assert_eq!(field.accessible_label().unwrap(), labels[i]);
                assert_eq!(bounds(), initial);
            }
            let toggle = find(manual);
            toggle.invoke_accessible_default_action();
            assert_eq!(bounds(), initial);
            assert!(find(save).absolute_position().y > save_y);
            toggle.invoke_accessible_default_action();
            assert_eq!(bounds(), initial);
            assert_eq!(find(save).absolute_position().y, save_y);
        }
    }
}

#[test]
fn mac_function_recorder_keyboard_and_hyper() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::Key;
    let ui = function_window();
    ui.show().unwrap();
    let weak = ui.as_weak();
    ui.on_record_function(move |field| weak.unwrap().set_function_recording(field));
    assert!(tab_to(&ui, "触发键 未设置"));
    press_key(&ui, Key::Return);
    assert_eq!(ui.get_function_recording(), 1);
    ui.set_function_recording(0);
    assert!(tab_to(&ui, "目标键 标准功能键"));
    press_key(&ui, Key::Space);
    assert_eq!(ui.get_function_recording(), 2);
    ui.set_function_recording(0);
    ui.set_hyper(HyperRow {
        show_status: true,
        ..Default::default()
    });
    for label in ["触发键 未设置", "目标键 标准功能键"] {
        let field = ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .unwrap();
        assert_eq!(field.accessible_enabled(), Some(false));
        field.invoke_accessible_default_action();
        assert_eq!(ui.get_function_recording(), 0);
    }
}

#[test]
fn function_fields_clear_only_the_draft() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::Key;
    let ui = function_window();
    let rule = Rule::new("org.test", "shift+f4", "shift+f16").unwrap();
    ui.set_function_rows(ModelRc::new(VecModel::from(vec![function_row(
        &rule,
        "DiffCode".into(),
    )])));
    ui.show().unwrap();
    let find = |label: &str| {
        ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .unwrap()
    };
    let save = find("保存规则");
    find("载入").invoke_accessible_default_action();
    assert_eq!(find("⇧F4").size().width, 112.);
    assert_eq!(find("⇧F16").size().width, 132.);
    assert!(tab_to(&ui, "目标键 ⇧F16"));
    press_key(&ui, Key::Backspace);
    assert_eq!(ui.get_function_output_kind(), 0);
    assert!(ui.get_function_output_text().is_empty());
    assert_eq!(save.accessible_enabled(), Some(true));
    assert!(tab_to(&ui, "触发键 ⇧F4"));
    press_key(&ui, Key::Delete);
    assert!(!ui.get_function_shift());
    assert_eq!(ui.get_function_key_index(), 0);
    assert_eq!(save.accessible_enabled(), Some(false));
    assert_eq!(ui.get_function_app(), "org.test");
    find("载入").invoke_accessible_default_action();
    assert_eq!(save.accessible_enabled(), Some(true));
    let clear = ElementHandle::find_by_accessible_label(&ui, "清除").collect::<Vec<_>>();
    assert_eq!(clear.len(), 2);
    clear[1].invoke_accessible_default_action();
    assert_eq!(ui.get_function_output_kind(), 0);
    clear[0].invoke_accessible_default_action();
    assert_eq!(save.accessible_enabled(), Some(false));
    let saved = ui.get_function_rows().row_data(0).unwrap();
    assert_eq!(saved.input.key, "⇧F4");
    assert_eq!(saved.target.key, "⇧F16");
    assert_eq!(saved.target.keys.row_count(), 2);
}

// 按组件名读取实际键帽区域需要 Slint 的调试信息。
#[cfg(debug_assertions)]
#[test]
fn function_shortcuts_center_or_leave_space_for_clear() {
    use i_slint_backend_testing::ElementHandle;
    let ui = function_window();
    ui.set_function_output_kind(1);
    ui.set_function_output_text("f16".into());
    ui.show().unwrap();
    let caps = || {
        ElementHandle::find_by_element_type_name(&ui, "KeyCaps")
            .next()
            .unwrap()
    };
    let field = ElementHandle::find_by_accessible_label(&ui, "目标键 F16")
        .next()
        .unwrap();
    let center = |e: &ElementHandle| e.absolute_position().x + e.size().width / 2.;
    assert!((center(&caps()) - center(&field)).abs() <= 0.5);
    ui.set_function_output_text("ctrl+alt+shift+cmd+page_down".into());
    let clear = ElementHandle::find_by_accessible_label(&ui, "清除")
        .find(|e| e.accessible_enabled() == Some(true))
        .unwrap();
    let keys = caps();
    assert!(keys.absolute_position().x >= field.absolute_position().x);
    assert!(keys.absolute_position().x + keys.size().width <= clear.absolute_position().x);
}

#[test]
fn function_invalid_output_cannot_be_saved_as_a_shortcut() {
    use i_slint_backend_testing::ElementHandle;
    let ui = function_window();
    ui.set_function_app("org.test".into());
    ui.set_function_key_index(12);
    ui.set_function_output_kind(1);
    ui.show().unwrap();
    let find = |label: &str| {
        ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .unwrap()
    };
    let save = find("保存规则");
    for input in ["shift+f21", "cmd+cmd+a", "ctrl+"] {
        ui.set_function_output_text(input.into());
        assert_eq!(save.accessible_enabled(), Some(false), "{input}");
        assert!(find("目标键 快捷键无效").size().width > 0.);
    }
    ElementHandle::find_by_accessible_label(&ui, "清除")
        .nth(1)
        .unwrap()
        .invoke_accessible_default_action();
    assert!(ui.get_function_output_text().is_empty());
    assert_eq!(save.accessible_enabled(), Some(true));
    ui.set_function_output_kind(1);
    ui.set_function_output_text("ctrl+alt+shift+cmd+f20".into());
    assert_eq!(save.accessible_enabled(), Some(true));
    assert!(find("目标键 ⌃⌥⇧⌘F20").size().width > 0.);
    ui.set_function_output_text("  ".into());
    assert_eq!(save.accessible_enabled(), Some(true));
    assert!(find("目标键 标准功能键").size().width > 0.);
}

#[test]
fn mac_function_modifiers_keep_their_positions_when_toggled() {
    use i_slint_backend_testing::ElementHandle;
    let ui = function_window();
    ui.set_function_key_index(1);
    ui.show().unwrap();
    ElementHandle::find_by_accessible_label(&ui, "▸ 手动设置")
        .next()
        .unwrap()
        .invoke_accessible_default_action();
    for lang in [Lang::Zh, Lang::En] {
        select_language(lang).unwrap();
        for width in [920., 760.] {
            ui.window().set_size(slint::LogicalSize::new(width, 590.));
            // 默认只显示触发键的修饰键，选择 F13 后再检查目标键一行。
            for (row, kind) in [(0, 0), (1, 2)] {
                ui.set_function_output_kind(kind);
                let keys = ["⇧", "⌃", "⌥", "⌘"].map(|label| {
                    ElementHandle::find_by_accessible_label(&ui, label)
                        .nth(row)
                        .unwrap()
                });
                let layout = || {
                    // 让勾选状态对应的条件控件完成更新，再读取布局。
                    i_slint_backend_testing::mock_elapsed_time(Duration::ZERO);
                    keys.each_ref()
                        .map(|k| (k.absolute_position().x, k.size().width))
                };
                let initial = layout();
                let (last_x, last_width) = initial[3];
                assert!(last_x + last_width <= width - 28.);
                for checked in [true, false] {
                    for key in &keys {
                        key.mock_single_click(slint::platform::PointerEventButton::Left);
                        assert_eq!(key.accessible_checked(), Some(checked));
                        assert_eq!(layout(), initial, "{lang:?} width={width} row={row}");
                    }
                }
            }
        }
    }
}

#[test]
fn mac_function_keys_page_select_save_load_and_remove() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_mac(true);
    ui.set_page(0);
    ui.show().unwrap();
    nav_item(&ui, "应用功能键").invoke_accessible_default_action();
    assert_eq!(ui.get_page(), 10);
    let saved = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let dest = saved.clone();
    ui.on_save_function(move |app, from, to| {
        dest.borrow_mut()
            .push((app.to_string(), from.to_string(), to.to_string()))
    });
    ui.set_function_app("org.first".into());
    let click = |label: &str| {
        ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .unwrap()
            .invoke_accessible_default_action()
    };
    let save = ElementHandle::find_by_accessible_label(&ui, "保存规则")
        .next()
        .unwrap();
    assert_eq!(save.accessible_enabled(), Some(false));
    click("▸ 手动设置");
    let input = combobox(&ui, "功能键");
    assert_eq!(input.accessible_value().unwrap(), "未设置");
    input.invoke_accessible_increment_action();
    assert_eq!(save.accessible_enabled(), Some(true));
    click("保存规则");
    assert_eq!(
        saved.borrow()[0],
        ("org.first".into(), "F1".into(), "".into())
    );
    let rule = Rule::new("org.second", "shift+f4", "shift+f16").unwrap();
    ui.set_function_rows(ModelRc::new(VecModel::from(vec![function_row(
        &rule,
        String::new(),
    )])));
    click("载入");
    click("保存规则");
    assert_eq!(
        saved.borrow()[1],
        ("org.second".into(), "shift+F4".into(), "shift+f16".into())
    );
    assert_eq!(ui.get_function_app(), "org.second");
    ui.set_function_name("Second".into());
    ui.set_function_ctrl(true);
    ui.set_function_alt(true);
    ui.set_function_cmd(true);
    ui.set_function_output_kind(5);
    ui.set_function_extra_shift(true);
    ui.set_function_extra_ctrl(true);
    ui.set_function_extra_alt(true);
    ui.set_function_extra_cmd(true);
    let removed = std::rc::Rc::new(std::cell::Cell::new(-1));
    let idx = removed.clone();
    ui.on_remove_function(move |i| idx.set(i));
    click("重置表单");
    assert!(ui.get_function_app().is_empty() && ui.get_function_name().is_empty());
    assert_eq!(ui.get_function_key_index(), 0);
    assert!(!ui.get_function_shift() && !ui.get_function_ctrl());
    assert!(!ui.get_function_alt() && !ui.get_function_cmd());
    assert_eq!(ui.get_function_output_kind(), 0);
    assert!(ui.get_function_output_text().is_empty());
    assert!(!ui.get_function_extra_shift() && !ui.get_function_extra_ctrl());
    assert!(!ui.get_function_extra_alt() && !ui.get_function_extra_cmd());
    assert_eq!(ui.get_function_rows().row_count(), 1);
    assert_eq!(saved.borrow().len(), 2);
    assert_eq!(removed.get(), -1);
    click("载入");
    assert_eq!(ui.get_function_app(), "org.second");
    assert_eq!(ui.get_function_key_index(), 4);
    assert!(ui.get_function_shift());
    assert_eq!(ui.get_function_output_text(), "shift+f16");
    click("删除");
    assert_eq!(removed.get(), 0);
}

#[cfg(target_os = "macos")]
#[test]
fn function_capture_only_fills_the_selected_field() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "function-record-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    let _peer = listener.accept().unwrap();
    let mut app = App::new(&ui, conn, Lang::Zh);
    ui.set_mac(true);
    ui.set_ready(true);
    ui.set_page(10);
    ui.set_function_app("org.test".into());
    ui.show().unwrap();
    let saved = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let dest = saved.clone();
    ui.on_save_function(move |_, from, to| {
        dest.borrow_mut().push((from.to_string(), to.to_string()))
    });
    let click = |label: &str| {
        ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .unwrap()
            .invoke_accessible_default_action()
    };
    let weak = ui.as_weak();
    ui.on_record_function(move |field| weak.unwrap().set_function_recording(field));
    let capture = |shortcut: &str| RecordOutcome::Captured {
        shortcut: shortcut.into(),
    };
    click("触发键 未设置");
    assert_eq!(ui.get_function_recording(), 1);
    app.finish_function(&ui, &capture("shift+f4"));
    assert_eq!(ui.get_function_key_index(), 4);
    assert!(ui.get_function_shift());
    let shown = |label: &str| {
        ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .is_some()
    };
    assert!(shown("触发键 ⇧F4"));
    click("目标键 标准功能键");
    assert_eq!(ui.get_function_recording(), 2);
    let prompt = || ElementHandle::find_by_accessible_label(&ui, "按下组合键…（Esc 取消）").next();
    assert!(prompt().is_some());
    app.finish_function(&ui, &RecordOutcome::Cancelled);
    assert!(shown("目标键 标准功能键"));
    assert!(prompt().is_none());
    click("目标键 标准功能键");
    app.finish_function(&ui, &capture("shift+cmd+right_bracket"));
    assert!(prompt().is_none());
    assert!(shown("目标键 ⇧⌘]"));
    assert!(saved.borrow().is_empty());
    click("保存规则");
    assert_eq!(
        saved.borrow()[0],
        ("shift+F4".into(), "shift+cmd+right_bracket".into())
    );
    click("触发键 ⇧F4");
    app.finish_function(&ui, &capture("f16"));
    assert!(app.model.notice.take().is_some());
    click("触发键 ⇧F4");
    app.finish_function(&ui, &capture("cmd+a"));
    assert_eq!(ui.get_function_key_index(), 4);
    assert!(app.model.notice.is_some());
    click("目标键 ⇧⌘]");
    app.finish_function(&ui, &RecordOutcome::Cancelled);
    assert_eq!(
        ui.get_function_output_text().as_str(),
        "shift+cmd+right_bracket"
    );
    click("▸ 手动设置");
    let menu = combobox(&ui, "目标快捷键");
    assert_eq!(menu.accessible_value().unwrap(), "自定义");
    for _ in 0..4 {
        menu.invoke_accessible_increment_action();
    }
    assert_eq!(ui.get_function_output_kind(), 5); // 自定义 → F16
    ElementHandle::find_by_accessible_label(&ui, "⇧")
        .last()
        .unwrap()
        .invoke_accessible_default_action();
    click("目标键 ⇧F16");
    assert_eq!(menu.accessible_value().unwrap(), "F16");
    assert!(prompt().is_some());
    app.finish_function(&ui, &RecordOutcome::Cancelled);
    assert_eq!(menu.accessible_value().unwrap(), "F16");
    assert!(ui.get_function_extra_shift());
    click("▾ 手动设置");
    assert!(shown("目标键 ⇧F16"));
    click("▸ 手动设置");
    assert_eq!(
        combobox(&ui, "目标快捷键").accessible_value().unwrap(),
        "F16"
    );
    assert!(ui.get_function_extra_shift());
    click("保存规则");
    assert_eq!(saved.borrow()[1], ("shift+F4".into(), "shift+F16".into()));
    ui.set_page(0);
    slint::platform::update_timers_and_animations();
    ui.set_page(10);
    slint::platform::update_timers_and_animations();
    click("保存规则");
    assert_eq!(saved.borrow()[2], ("shift+F4".into(), "shift+F16".into()));
    click("目标键 ⇧F16");
    app.finish_function(&ui, &capture("cmd+a"));
    assert!(shown("目标键 ⌘A"));
    ui.set_function_output_kind(2);
    assert!(shown("目标键 F13"), "新目标不应继承旧目标的 Shift");
    click("触发键 ⇧F4");
    app.finish_function(&ui, &capture("f7"));
    ui.set_function_output_kind(0);
    assert!(shown("目标键 标准功能键"));
    click("保存规则");
    assert_eq!(saved.borrow()[3], ("F7".into(), "".into()));
    click("触发键 F7");
    ui.set_page(0);
    app.page_changed();
    assert_eq!(ui.get_function_recording(), 0);
    ui.set_page(10);
    app.finish_function(&ui, &capture("f1"));
    assert_eq!(ui.get_function_key_index(), 7);
}

#[cfg(target_os = "macos")]
#[test]
fn function_capture_ipc_cancel_ignores_late_message() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "function-ipc-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let (send, received) = std::sync::mpsc::channel();
    let conn = conn::start(
        &endpoint,
        move |msg| {
            let _ = send.send(msg);
        },
        || {},
    )
    .unwrap();
    let (mut tx, mut rx) = listener.accept().unwrap();
    let mut app = App::new(&ui, conn, Lang::Zh);
    assert!(matches!(
        rx.recv::<ClientMsg>().unwrap(),
        Some(ClientMsg::Hello { .. })
    ));
    app.on_msg(ServerMsg::Hello {
        protocol: tabtile_ipc::PROTOCOL,
    });
    ui.set_page(10);
    app.page_changed();
    assert!(matches!(
        rx.recv::<ClientMsg>().unwrap(),
        Some(ClientMsg::GetState)
    ));
    app.record_function(2);
    assert!(matches!(
        rx.recv::<ClientMsg>().unwrap(),
        Some(ClientMsg::RecordFunction { seq: 1 })
    ));
    assert!(app.model.waiting);
    app.cancel_function();
    assert!(matches!(
        rx.recv::<ClientMsg>().unwrap(),
        Some(ClientMsg::CancelRecord)
    ));
    tx.send(&ServerMsg::Recorded {
        outcome: RecordOutcome::Captured {
            shortcut: "shift+f16".into(),
        },
    })
    .unwrap();
    app.on_msg(received.recv_timeout(Duration::from_secs(2)).unwrap());
    assert!(ui.get_function_output_text().is_empty());
    assert_eq!(ui.get_function_recording(), 0);
}

#[cfg(target_os = "macos")]
#[test]
fn opening_quit_dialog_cancels_function_capture() {
    let ui = function_window();
    ui.show().unwrap();
    let weak = ui.as_weak();
    ui.on_record_function(move |field| weak.unwrap().set_function_recording(field));
    ui.set_function_recording(2);
    nav_item(&ui, "退出 TabTile").invoke_accessible_default_action();
    assert_eq!(ui.get_function_recording(), 0);
}

#[test]
fn function_entry_hidden_on_windows() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_mac(false);
    ui.set_ready(true);
    ui.set_page(10);
    ui.show().unwrap();
    for label in ["应用功能键", "触发键 未设置", "目标键 标准功能键"] {
        assert!(
            i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, label)
                .next()
                .is_none()
        );
    }
}

/// 侧栏在“自定义尺寸”之后有“显示器”，点它进入第 5 页并显示该页标题。
#[test]
fn nav_includes_displays_page() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(0);
    ui.show().unwrap();
    nav_item(&ui, "显示器").invoke_accessible_default_action();
    assert_eq!(ui.get_page(), 5);
    assert!(
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(
            &ui,
            "编号按排布从左到右、再从上到下"
        )
        .next()
        .is_some()
    );
}

/// 点过侧栏后，上下方向键在 0–8 页之间移动，到两端停住。
#[test]
fn sidebar_arrow_keys_move_between_pages() {
    use slint::platform::{Key, WindowEvent};
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(0);
    ui.show().unwrap();
    let press = |key: Key| {
        let text: slint::SharedString = key.into();
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    };
    nav_item(&ui, "通用").mock_single_click(slint::platform::PointerEventButton::Left);
    press(Key::DownArrow);
    assert_eq!(ui.get_page(), 1);
    ui.set_page(8);
    press(Key::DownArrow);
    assert_eq!(ui.get_page(), 8);
    press(Key::UpArrow);
    assert_eq!(ui.get_page(), 7);
}

/// 回调收到的行号记录。
type Calls = std::rc::Rc<std::cell::RefCell<Vec<i32>>>;

/// 布局快捷键页的两行测试数据（左半已设置、右半已设置），返回可原地改行的模型，并记录录制与清除回调的行号。
fn bindings_fixture(ui: &AppWindow) -> (std::rc::Rc<VecModel<ShortcutRow>>, Calls, Calls) {
    let row = |label: &str, key: &str, keys: &[&str], header: bool, last: bool| ShortcutRow {
        category: "半屏".into(),
        header,
        last,
        label: label.into(),
        key: key.into(),
        keys: ModelRc::new(VecModel::from(
            keys.iter()
                .map(|k| slint::SharedString::from(*k))
                .collect::<Vec<_>>(),
        )),
        bound: true,
        ..Default::default()
    };
    let rows = std::rc::Rc::new(VecModel::from(vec![
        row("左半", "⌃⌥←", &["⌃", "⌥", "←"], true, false),
        row("右半", "⌃⌥→", &["⌃", "⌥", "→"], false, true),
    ]));
    ui.set_binding_rows(ModelRc::from(rows.clone()));
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let cleared = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let r = recorded.clone();
    ui.on_binding_record(move |i| r.borrow_mut().push(i));
    let c = cleared.clone();
    ui.on_binding_clear(move |i| c.borrow_mut().push(i));
    ui.set_ready(true);
    ui.set_page(3);
    ui.show().unwrap();
    (rows, recorded, cleared)
}

/// 派发一次按键（按下并抬起）。
fn press_key(ui: &AppWindow, key: slint::platform::Key) {
    use slint::platform::WindowEvent;
    let text: slint::SharedString = key.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

/// 清除按钮不悬停也能经辅助功能触发。
#[test]
fn shortcut_field_clear_button_without_hover() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let (_rows, _recorded, cleared) = bindings_fixture(&ui);
    ElementHandle::find_by_accessible_label(&ui, "清除")
        .next()
        .unwrap()
        .invoke_accessible_default_action();
    assert_eq!(*cleared.borrow(), [0]);
}

/// 点过录制框后（未在录制），按 Delete 清除该行。
#[test]
fn shortcut_field_delete_clears_when_focused() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let (_rows, recorded, cleared) = bindings_fixture(&ui);
    ElementHandle::find_by_accessible_label(&ui, "左半 ⌃⌥←")
        .next()
        .unwrap()
        .mock_single_click(slint::platform::PointerEventButton::Left);
    assert_eq!(*recorded.borrow(), [0]);
    press_key(&ui, slint::platform::Key::Delete);
    assert_eq!(*cleared.borrow(), [0]);
}

/// 布局快捷键与应用功能键共用键盘操作，录制中不能重复启动或清除。
#[test]
fn shortcut_field_keyboard_activation_and_recording_guard() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::{Key, WindowEvent};
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let (rows, recorded, cleared) = bindings_fixture(&ui);
    assert!(tab_to(&ui, "左半 ⌃⌥←"));
    for key in [Key::Return, Key::Space, Key::Delete, Key::Backspace] {
        ui.window()
            .dispatch_event(WindowEvent::KeyPressRepeated { text: key.into() });
    }
    assert!(recorded.borrow().is_empty(), "按键自动重复不应启动录制");
    assert!(cleared.borrow().is_empty());
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Space.into(),
    });
    press_key(&ui, Key::Tab);
    assert_ne!(focused_label(&ui).as_deref(), Some("左半 ⌃⌥←"));
    press_key(&ui, Key::Backtab);
    assert_eq!(focused_label(&ui).as_deref(), Some("左半 ⌃⌥←"));
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Space.into(),
    });
    assert!(recorded.borrow().is_empty(), "焦点离开时应取消启动");
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });
    ui.window().dispatch_event(WindowEvent::KeyPressRepeated {
        text: Key::Return.into(),
    });
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Space.into(),
    });
    assert!(recorded.borrow().is_empty(), "松开启动键前不得启用系统录制");
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Return.into(),
    });
    assert_eq!(*recorded.borrow(), [0]);
    let mut first = rows.row_data(0).unwrap();
    first.recording = true;
    rows.set_row_data(0, first);
    for key in [Key::Return, Key::Space, Key::Delete, Key::Backspace] {
        press_key(&ui, key);
    }
    assert_eq!(*recorded.borrow(), [0]);
    ElementHandle::find_by_accessible_label(&ui, "清除")
        .next()
        .unwrap()
        .invoke_accessible_default_action();
    assert!(cleared.borrow().is_empty());
}

/// 找到可访问角色为下拉框、名称为 `label` 的元素。
fn combobox(ui: &AppWindow, label: &str) -> i_slint_backend_testing::ElementHandle {
    i_slint_backend_testing::ElementHandle::find_by_accessible_label(ui, label)
        .find(|e| e.accessible_role() == Some(i_slint_core::items::AccessibleRole::Combobox))
        .unwrap()
}

/// 通用页的界面语言菜单：辅助功能的“增加”改选下一项并回报序号。
#[test]
fn popup_button_steps_with_increment() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(0);
    ui.show().unwrap();
    let changed = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let observed = changed.clone();
    ui.on_language_changed(move |i| observed.borrow_mut().push(i));
    let menu = combobox(&ui, "界面语言");
    menu.invoke_accessible_increment_action();
    assert_eq!(*changed.borrow(), [1]);
    assert_eq!(menu.accessible_value().unwrap(), "简体中文");
}

/// 已在最后一项时再“增加”，序号不变也不回报。
#[test]
fn popup_button_stays_in_range() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(0);
    ui.set_language(2);
    ui.show().unwrap();
    let changed = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let observed = changed.clone();
    ui.on_language_changed(move |i| observed.borrow_mut().push(i));
    let menu = combobox(&ui, "界面语言");
    menu.invoke_accessible_increment_action();
    assert!(changed.borrow().is_empty());
    assert_eq!(menu.accessible_value().unwrap(), "English");
}

/// 切换器页的套标签测试数据：`n` 套，第 i 套名为“第 i 套”、组合键为 ⌘Tab。
fn set_tabs(n: usize) -> ModelRc<SetTabData> {
    let tabs: Vec<SetTabData> = (1..=n)
        .map(|i| SetTabData {
            title: format!("第 {i} 套").into(),
            key: "⌘Tab".into(),
            keys: ModelRc::new(VecModel::from(vec![
                slint::SharedString::from("⌘"),
                slint::SharedString::from("Tab"),
            ])),
        })
        .collect();
    ModelRc::new(VecModel::from(tabs))
}

/// 只有一套时不出现“删除此套”；多于一套时出现，并可经辅助功能删除。
#[test]
fn delete_set_only_with_multiple_sets() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(6);
    ui.set_switcher_tabs(set_tabs(1));
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "删除此套").count(),
        0
    );
    ui.set_switcher_tabs(set_tabs(2));
    let deleted = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed = deleted.clone();
    ui.on_switcher_delete(move || observed.set(true));
    ElementHandle::find_by_accessible_label(&ui, "删除此套")
        .next()
        .unwrap()
        .invoke_accessible_default_action();
    assert!(deleted.get());
}

/// 套标签是可访问的标签页，激活后选中该套。
#[test]
fn set_tabs_select_on_activate() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(6);
    ui.set_switcher_tabs(set_tabs(3));
    let selected = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let observed = selected.clone();
    ui.on_switcher_select(move |i| observed.borrow_mut().push(i));
    let tab = i_slint_backend_testing::ElementQuery::from_root(&ui)
        .match_descendants()
        .match_accessible_role(i_slint_core::items::AccessibleRole::Tab)
        .find_all()
        .into_iter()
        .find(|e| {
            e.accessible_label()
                .is_some_and(|l| l.starts_with("第 2 套"))
        })
        .unwrap();
    tab.invoke_accessible_default_action();
    assert_eq!(*selected.borrow(), [1]);
    assert_eq!(ui.get_switcher_current(), 1);
}

/// 录到的组合被占用：该行出现“交换”和“用到这里”，点击各回调一次；处理时两处改动只提交一次，提示随即消失。
/// 用到新的一套时，切换器页先显示“用到这里”，处理后切到新的一套。
#[test]
fn taken_shortcut_can_be_swapped_or_used_here() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-taken-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    // 对端把收到的消息读掉，不读的话套接字缓冲区写满后发送会卡住。
    let (_tx, mut rx) = listener.accept().unwrap();
    std::thread::spawn(move || while let Ok(Some(_)) = rx.recv::<ClientMsg>() {});
    let mut app = App::new(&ui, conn, Lang::Zh);
    app.on_msg(ServerMsg::Hello {
        protocol: tabtile_ipc::PROTOCOL,
    });
    let mut cfg = Config {
        display_shortcuts: vec![Some("ctrl+alt+shift+cmd+1".parse().unwrap())],
        ..Config::default()
    };
    cfg.custom_sizes = vec![CustomSize {
        name: "IM".into(),
        shortcut: Some("ctrl+shift+cmd+1".parse().unwrap()),
        position: tabtile_core::custom::Position::Top,
        width: Some(0.6),
        height: Some(0.9),
        display: TargetDisplay::Same,
    }];
    let state = |ack, cfg: &Config| ServerMsg::State {
        ack,
        state: Box::new(tabtile_ipc::State {
            lang: Lang::Zh,
            config: tabtile_core::config::to_value(cfg),
            conflicts: vec![],
            paused: false,
            accessibility: Some(true),
            screen_capture: Some(true),
            login_item: LoginState::Off,
            version: String::new(),
            config_path: String::new(),
            app_names: Default::default(),
            config_notice: None,
            update: Default::default(),
            displays: Vec::new(),
            hyper: Default::default(),
            #[cfg(target_os = "macos")]
            function_key_notice: None,
        }),
    };
    app.on_msg(state(None, &cfg));
    let calls: Calls = Default::default();
    let (swap, take) = (calls.clone(), calls.clone());
    let conflict = ui.global::<RecordConflict>();
    conflict.on_swap(move || swap.borrow_mut().push(0));
    conflict.on_take(move || take.borrow_mut().push(1));
    let count = |label: &str| ElementHandle::find_by_accessible_label(&ui, label).count();
    let click = |label: &str| {
        ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .unwrap()
            .invoke_accessible_default_action()
    };
    let taken = |app: &mut App, target| {
        app.record(target);
        app.on_msg(ServerMsg::Recorded {
            outcome: RecordOutcome::Conflict {
                shortcut: "ctrl+alt+shift+cmd+1".into(),
                reason: "原因".into(),
            },
        });
        let (seq, cfg) = (app.model.seq, app.model.cfg.clone());
        app.on_msg(state(Some(seq), &cfg));
    };

    ui.set_page(4);
    assert_eq!((count("交换"), count("用到这里")), (0, 0));
    taken(&mut app, BindingTarget::Custom(0));
    assert_eq!((count("交换"), count("用到这里")), (1, 1));
    click("交换");
    click("用到这里");
    assert_eq!(*calls.borrow(), [0, 1]);
    let seq = app.model.seq;
    app.resolve_conflict(Resolve::Swap);
    assert_eq!(app.model.seq, seq + 1, "两处改动只提交一次");
    let bound = |app: &App, t| binding(&app.model.cfg, t).map(|s| s.to_string());
    assert_eq!(
        bound(&app, BindingTarget::Custom(0)).as_deref(),
        Some("ctrl+alt+shift+cmd+1")
    );
    assert_eq!(
        bound(&app, BindingTarget::Display(0)).as_deref(),
        Some("ctrl+shift+cmd+1")
    );
    assert_eq!((count("交换"), count("用到这里")), (0, 0));
    app.resolve_conflict(Resolve::Swap);
    assert_eq!(app.model.seq, seq + 1, "没有提示时不响应");

    let current = app.model.cfg.clone();
    app.on_msg(state(Some(seq + 1), &current));
    ui.set_page(6);
    taken(&mut app, BindingTarget::NewSwitcherSet);
    assert_eq!((count("交换"), count("用到这里")), (0, 1));
    let sets = app.model.cfg.switcher.sets.len();
    app.resolve_conflict(Resolve::Take);
    assert_eq!(app.model.cfg.switcher.sets.len(), sets + 1);
    assert_eq!(bound(&app, BindingTarget::Custom(0)), None);
    let (seq, cfg) = (app.model.seq, app.model.cfg.clone());
    app.on_msg(state(Some(seq), &cfg));
    assert_eq!(usize::try_from(ui.get_switcher_current()).unwrap(), sets);
}

/// 布局快捷键页内容多、需要滚动时，带提示的行要撑高到放下红字和处理按钮，不能压到下一行；其余行仍是 44px 加分隔线。
#[test]
fn row_grows_to_fit_its_note() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(3);
    let rows: Vec<ShortcutRow> = (0..38)
        .map(|i| ShortcutRow {
            label: format!("动作 {i}").into(),
            key: "未设置".into(),
            note: FieldNote {
                text: if i == 1 { "没有保存" } else { "" }.into(),
                can_swap: false,
                can_take: i == 1,
            },
            ..Default::default()
        })
        .collect();
    ui.set_binding_rows(ModelRc::new(VecModel::from(rows)));
    ui.window().set_size(slint::LogicalSize::new(920.0, 680.0));
    ui.show().unwrap();
    let find = |label: &str| {
        ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .unwrap()
    };
    let take = find("用到这里");
    let next = find("动作 2 未设置");
    let (bottom, top) = (
        take.absolute_position().y + take.size().height,
        next.absolute_position().y,
    );
    assert!(bottom <= top, "按钮底边 {bottom} 压过下一行 {top}");
    assert_eq!(find("动作 3 未设置").absolute_position().y - top, 45.0);
}

/// 最窄的窗口里，中英文提示不论长短（含一长串没有空格的名称）都在行内换行：“编辑”“删除”和处理按钮仍在窗口内，
/// 行名称不被挤没，提示和按钮不压到下一行。
#[test]
fn long_note_wraps_within_narrow_window() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let owners = [
        "移到第 1 块显示器".to_owned(),
        "a fairly long custom size name made of several words".to_owned(),
        "W".repeat(60),
    ];
    for (lang, take, swap, delete) in [
        (Lang::Zh, "用到这里", "交换", "删除"),
        (Lang::En, "Use here", "Swap", "Delete"),
    ] {
        select_language(lang).unwrap();
        for owner in &owners {
            let text = lang.record_taken("✦1", owner);
            let rows: Vec<ShortcutRow> = (0..2)
                .map(|i| ShortcutRow {
                    label: format!("Chat window {i}").into(),
                    summary: "0.6 × 0.9".into(),
                    key: "-".into(),
                    note: FieldNote {
                        text: if i == 0 { text.as_str() } else { "" }.into(),
                        can_swap: i == 0,
                        can_take: i == 0,
                    },
                    ..Default::default()
                })
                .collect();
            ui.set_custom_rows(ModelRc::new(VecModel::from(rows)));
            ui.set_ready(true);
            ui.set_page(4);
            ui.window().set_size(slint::LogicalSize::new(760.0, 520.0));
            ui.show().unwrap();
            slint::platform::update_timers_and_animations();
            let bounds = |label: &str| {
                let e = ElementHandle::find_by_accessible_label(&ui, label)
                    .next()
                    .unwrap();
                let (at, size) = (e.absolute_position(), e.size());
                (at.x, at.y, at.x + size.width, at.y + size.height)
            };
            let (note, name) = (bounds(&text), bounds("Chat window 0"));
            assert!(bounds(delete).2 <= 760.0 - 28.0, "{text}");
            assert!(bounds(take).2 <= bounds(delete).0, "{text}");
            assert!(bounds(swap).2 <= bounds(take).0, "{text}");
            assert!(name.2 - name.0 >= 80.0 && name.2 <= note.0, "{text}");
            assert!(note.3 <= bounds(take).1, "{text}");
            assert!(bounds(take).3 <= bounds("Chat window 1 -").1, "{text}");
        }
    }
}

/// 新增一套的录制进行中：标签行末尾显示录制提示，不显示“新增”。
#[test]
fn adding_set_shows_recording_tab() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(6);
    ui.set_switcher_tabs(set_tabs(2));
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "新增").count(),
        1
    );
    ui.set_switcher_adding(true);
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "按下组合键…（Esc 取消）").count(),
        1
    );
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "新增").count(),
        0
    );
}

/// 应用范围为当前应用时只显示“显示浏览器标签页”，其他范围只显示合并开关；两项取值互不影响，
/// 标签说明按平台列出受支持的浏览器。
#[test]
fn switcher_shows_only_applicable_toggle() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(6);
    ui.set_switcher_tabs(set_tabs(1));
    ui.set_switcher_fields(ModelRc::new(VecModel::from(vec![FieldRow {
        field: 0,
        label: "应用".into(),
        options: ModelRc::new(VecModel::from(vec![slint::SharedString::from("当前应用")])),
        index: 0,
    }])));
    let count = |label: &str| ElementHandle::find_by_accessible_label(&ui, label).count();
    ui.set_switcher_group(true);
    ui.set_switcher_browser_tabs(false);
    ui.set_mac(true);
    ui.set_switcher_apps_current(true);
    assert_eq!(count("显示浏览器标签页"), 1);
    assert_eq!(count("同一应用的窗口合并为一项"), 0);
    assert_eq!(count("按窗口列出 Chrome、Edge 和 Safari 的所有标签页。"), 1);
    ui.set_mac(false);
    assert_eq!(count("按窗口列出 Chrome 和 Edge 的所有标签页。"), 1);
    ui.set_switcher_apps_current(false);
    assert_eq!(count("显示浏览器标签页"), 0);
    assert_eq!(count("同一应用的窗口合并为一项"), 1);
    assert_eq!(count("切换时一并带出同一桌面上未最小化的窗口。"), 1);
    assert!(ui.get_switcher_group());
    assert!(!ui.get_switcher_browser_tabs());
    ui.set_switcher_apps_current(true);
    assert!(ui.get_switcher_group());
    assert!(!ui.get_switcher_browser_tabs());
}

/// 用键盘改“应用范围”后焦点仍在该下拉框（编辑后的刷新不重建字段行）：下一次 Tab 落到随范围显示的开关，
/// Shift+Tab 回到下拉框；在两种范围间来回切换，两个开关各自保留取值。
#[test]
fn switcher_scope_keyboard_keeps_focus() {
    use slint::platform::Key;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-scope-focus-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    // 每次编辑都发整份配置：对端持续读走，套接字缓冲区写满后发送会阻塞界面线程。
    let (_tx, mut rx) = listener.accept().unwrap();
    std::thread::spawn(move || while let Ok(Some(_)) = rx.recv::<ClientMsg>() {});
    APP.with_borrow_mut(|a| *a = Some(App::new(&ui, conn, Lang::Zh)));
    with_app(|a| {
        a.on_msg(ServerMsg::Hello {
            protocol: tabtile_ipc::PROTOCOL,
        })
    });
    let mut cfg = Config::default();
    cfg.switcher.sets[0].apps = AppScope::Current;
    cfg.switcher.sets[0].group_by_app = true;
    let state = tabtile_ipc::State {
        lang: Lang::Zh,
        config: tabtile_core::config::to_value(&cfg),
        conflicts: vec![],
        paused: false,
        accessibility: Some(true),
        screen_capture: Some(true),
        login_item: LoginState::Off,
        version: String::new(),
        config_path: String::new(),
        app_names: Default::default(),
        config_notice: None,
        update: Default::default(),
        displays: vec![],
        hyper: Default::default(),
        #[cfg(target_os = "macos")]
        function_key_notice: None,
    };
    with_app(|a| {
        a.on_msg(ServerMsg::State {
            ack: None,
            state: Box::new(state),
        })
    });
    // 与正式接线相同：改动交给 App 写入配置，再按新配置刷新界面。
    ui.on_switcher_field_changed(|f, i| {
        with_app(|a| {
            let field = SET_FIELDS[usize::try_from(f).unwrap()].0;
            let i = usize::try_from(i).unwrap();
            a.edit(move |c| set_field(c, 0, field, i));
        })
    });
    ui.on_switcher_group_toggled(|on| with_app(|a| a.edit(move |c| set_group_by_app(c, 0, on))));
    ui.on_switcher_browser_tabs_toggled(|on| {
        with_app(|a| a.edit(move |c| set_browser_tabs(c, 0, on)))
    });
    ui.set_page(6);
    ui.show().unwrap();
    assert!(tab_to(&ui, "应用范围"));
    // 当前应用 → 全部：合并行出现，焦点仍在下拉框，Tab 后空格切换的是合并开关。
    press_key(&ui, Key::UpArrow);
    assert!(!ui.get_switcher_apps_current());
    assert_eq!(focused_label(&ui).as_deref(), Some("应用范围"));
    press_key(&ui, Key::Tab);
    press_key(&ui, Key::Space);
    assert!(!ui.get_switcher_group());
    press_key(&ui, Key::Backtab);
    assert_eq!(focused_label(&ui).as_deref(), Some("应用范围"));
    // 全部 → 当前应用：标签页行出现，Tab 后空格切换的是标签页开关；合并开关保持刚才关掉的状态。
    press_key(&ui, Key::DownArrow);
    assert!(ui.get_switcher_apps_current());
    assert_eq!(focused_label(&ui).as_deref(), Some("应用范围"));
    press_key(&ui, Key::Tab);
    press_key(&ui, Key::Space);
    assert!(!ui.get_switcher_browser_tabs());
    press_key(&ui, Key::Backtab);
    assert_eq!(focused_label(&ui).as_deref(), Some("应用范围"));
    // 当前应用 → 除当前应用外：合并行回来且仍为关。
    press_key(&ui, Key::DownArrow);
    assert!(!ui.get_switcher_apps_current());
    assert!(!ui.get_switcher_group());
    assert_eq!(focused_label(&ui).as_deref(), Some("应用范围"));
    APP.with_borrow_mut(|a| *a = None);
}

/// 例外应用两张表都为空时，各有一句空状态说明，两组添加按钮都在。
#[test]
fn exceptions_empty_state_offers_add() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(7);
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "还没有切换例外。").count(),
        1
    );
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "还没有忽略的应用。").count(),
        2
    );
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "从运行中的应用添加…").count(),
        3
    );
}

/// 权限页用状态标记显示授权结果，每项一个。
#[test]
fn permission_badges_follow_state() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(1);
    ui.set_mac(true);
    ui.set_accessibility_status("已授权".into());
    ui.set_accessibility_granted(true);
    ui.set_capture_status("未授权".into());
    ui.set_capture_granted(false);
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "已授权").count(),
        1
    );
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "未授权").count(),
        1
    );
}

/// 布局快捷键页的 36 行测试数据：9 个类别（c0–c8，与布局页实际类别数相同）各 4 行，并打开该页。
fn show_category_rows(ui: &AppWindow) {
    let rows: Vec<ShortcutRow> = (0..36)
        .map(|i| ShortcutRow {
            category: format!("c{}", i / 4).into(),
            category_index: i / 4,
            header: i % 4 == 0,
            last: i % 4 == 3,
            label: format!("r{i}").into(),
            key: "未设置".into(),
            ..Default::default()
        })
        .collect();
    ui.set_binding_rows(ModelRc::new(VecModel::from(rows)));
    let cats: Vec<slint::SharedString> = (0..9).map(|k| format!("c{k}").into()).collect();
    ui.set_binding_categories(ModelRc::new(VecModel::from(cats)));
    ui.set_ready(true);
    ui.set_page(3);
    ui.show().unwrap();
    slint::platform::update_timers_and_animations();
}

/// 类别索引里名为 `label` 的一项（可访问角色为按钮，以区别于同名的类别标题文字）。
fn index_item(ui: &AppWindow, label: &str) -> Option<i_slint_backend_testing::ElementHandle> {
    i_slint_backend_testing::ElementHandle::find_by_accessible_label(ui, label)
        .find(|e| e.accessible_role() == Some(i_slint_core::items::AccessibleRole::Button))
}

/// 点类别索引跳到该类别：页面向下滚动，该项成为当前类别。
#[test]
fn category_index_jumps_to_category() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    show_category_rows(&ui);
    assert_eq!(
        index_item(&ui, "c0").unwrap().accessible_item_selected(),
        Some(true)
    );
    index_item(&ui, "c1")
        .unwrap()
        .invoke_accessible_default_action();
    slint::platform::update_timers_and_animations();
    assert!(ui.get_content_scroll() < 0.0);
    assert_eq!(
        index_item(&ui, "c1").unwrap().accessible_item_selected(),
        Some(true)
    );
    assert_eq!(
        index_item(&ui, "c0").unwrap().accessible_item_selected(),
        Some(false)
    );
}

/// 搜索时列表已被过滤，不显示类别索引。
#[test]
fn category_index_hidden_when_filtered() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    show_category_rows(&ui);
    assert!(index_item(&ui, "c0").is_some());
    ui.set_bindings_query("r1".into());
    slint::platform::update_timers_and_animations();
    assert!(index_item(&ui, "c0").is_none());
}

/// 引导页列出每套切换快捷键（套名加键帽）与一个布局快捷键示例。
#[test]
fn welcome_lists_shortcuts_as_keycaps() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_page(9);
    ui.set_switcher_tabs(set_tabs(2));
    let (_rows, _recorded, _cleared) = bindings_fixture(&ui);
    ui.set_page(9);
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "第 1 套 ⌘Tab").count(),
        1
    );
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "第 2 套 ⌘Tab").count(),
        1
    );
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "左半 ⌃⌥←").count(),
        1
    );
}

/// 当前键盘焦点所在元素的可访问名称；焦点落在控件内部无名称的元素上（如下拉按钮的 `FocusScope`）时取最近的有名称的上级。
fn focused_label(ui: &AppWindow) -> Option<String> {
    use i_slint_core::accessibility::AccessibleStringProperty;
    use i_slint_core::item_tree::ParentItemTraversalMode;
    let inner = i_slint_core::window::WindowInner::from_pub(ui.window());
    let mut item = inner.focus_item.borrow().upgrade()?;
    loop {
        if let Some(label) = item
            .accessible_string_property(AccessibleStringProperty::Label)
            .filter(|s| !s.is_empty())
        {
            return Some(label.to_string());
        }
        item = item.parent_item(ParentItemTraversalMode::StopAtPopups)?;
    }
}

/// 连按 Tab（最多 80 次），直到焦点落在可访问名称为 `label` 的元素上。
fn tab_to(ui: &AppWindow, label: &str) -> bool {
    (0..80).any(|_| {
        press_key(ui, slint::platform::Key::Tab);
        focused_label(ui).as_deref() == Some(label)
    })
}

/// 只用键盘也能新增一套、删除当前套：Tab 到达后按空格或回车触发。
#[test]
fn keyboard_reaches_set_actions() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(6);
    ui.set_switcher_tabs(set_tabs(2));
    ui.show().unwrap();
    let added = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed = added.clone();
    ui.on_switcher_add(move || observed.set(true));
    let deleted = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed = deleted.clone();
    ui.on_switcher_delete(move || observed.set(true));
    assert!(tab_to(&ui, "新增"));
    press_key(&ui, slint::platform::Key::Space);
    assert!(added.get());
    assert!(tab_to(&ui, "删除此套"));
    press_key(&ui, slint::platform::Key::Return);
    assert!(deleted.get());
}

/// 自定义尺寸行尾的“删除”可用 Tab 到达并用回车触发。
#[test]
fn keyboard_reaches_row_text_buttons() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(4);
    ui.set_custom_rows(ModelRc::new(VecModel::from(vec![ShortcutRow {
        label: "宽屏居中".into(),
        key: "未设置".into(),
        header: true,
        last: true,
        ..Default::default()
    }])));
    ui.show().unwrap();
    let deleted = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let observed = deleted.clone();
    ui.on_custom_delete(move |i| observed.borrow_mut().push(i));
    assert!(tab_to(&ui, "删除"));
    press_key(&ui, slint::platform::Key::Return);
    assert_eq!(*deleted.borrow(), [0]);
}

/// 菜单展开后方向键只移动候选项，回车才确认；Esc 收起时不改选。
#[test]
fn popup_open_commits_on_return_only() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(0);
    ui.show().unwrap();
    let changed = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let observed = changed.clone();
    ui.on_language_changed(move |i| observed.borrow_mut().push(i));
    let open =
        || combobox(&ui, "界面语言").mock_single_click(slint::platform::PointerEventButton::Left);
    open();
    press_key(&ui, slint::platform::Key::DownArrow);
    press_key(&ui, slint::platform::Key::Escape);
    assert!(changed.borrow().is_empty());
    assert_eq!(
        combobox(&ui, "界面语言").accessible_value().unwrap(),
        "跟随系统"
    );
    open();
    press_key(&ui, slint::platform::Key::DownArrow);
    assert!(changed.borrow().is_empty());
    press_key(&ui, slint::platform::Key::Return);
    assert_eq!(*changed.borrow(), [1]);
    let _ = ElementHandle::find_by_accessible_label(&ui, "界面语言").count();
}

/// 跳到最后一个类别时，即使滚动到底也停不到它的标题，索引仍选中该类别。
#[test]
fn category_index_selects_last_category() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    show_category_rows(&ui);
    index_item(&ui, "c8")
        .unwrap()
        .invoke_accessible_default_action();
    slint::platform::update_timers_and_animations();
    // 内容区确实滚到了底部（最后一类的标题停不到顶端），而不只是索引高亮：最后一行可见。
    assert!(ui.get_content_scroll() < 0.0);
    assert!(
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, "r35 未设置")
            .next()
            .is_some()
    );
    assert_eq!(
        index_item(&ui, "c8").unwrap().accessible_item_selected(),
        Some(true)
    );
    assert_eq!(
        index_item(&ui, "c7").unwrap().accessible_item_selected(),
        Some(false)
    );
}

/// 窗口矮到放不下整列索引时，索引自己滚动：跳到最后一类后把窗口压矮，该项仍在窗口里且被选中。
/// （测试接口只找得到没被完全裁掉的元素，所以先在够高的窗口里点，再压矮窗口。）
#[test]
fn category_index_keeps_current_visible_when_short() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.window().set_size(slint::LogicalSize::new(900.0, 800.0));
    show_category_rows(&ui);
    index_item(&ui, "c8")
        .unwrap()
        .invoke_accessible_default_action();
    slint::platform::update_timers_and_animations();
    ui.window().set_size(slint::LogicalSize::new(900.0, 200.0));
    slint::platform::update_timers_and_animations();
    let item = index_item(&ui, "c8").expect("c8 被裁到窗口外");
    assert_eq!(item.accessible_item_selected(), Some(true));
    assert!(item.absolute_position().y + item.size().height <= 200.0);
}

/// 打开通用页并设窗口大小（高 600，页面可滚动）。
fn show_general(ui: &AppWindow, width: f32) {
    ui.window().set_size(slint::LogicalSize::new(width, 600.0));
    ui.set_ready(true);
    ui.set_page(0);
    ui.show().unwrap();
    slint::platform::update_timers_and_animations();
}

/// 通用页右侧有 4 组索引，点“鼠标悬停聚焦”滚到该组并选中它。
#[test]
fn general_index_jumps_to_group() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    show_general(&ui, 900.0);
    for g in ["启动与外观", "窗口布局", "鼠标拖动窗口", "鼠标悬停聚焦"] {
        assert!(index_item(&ui, g).is_some(), "{g}");
    }
    index_item(&ui, "鼠标悬停聚焦")
        .unwrap()
        .invoke_accessible_default_action();
    slint::platform::update_timers_and_animations();
    assert!(ui.get_content_scroll() < 0.0);
    assert_eq!(
        index_item(&ui, "鼠标悬停聚焦")
            .unwrap()
            .accessible_item_selected(),
        Some(true)
    );
}

/// 窗口不到 820px 宽时不显示索引。
#[test]
fn general_index_hidden_when_narrow() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    show_general(&ui, 760.0);
    assert!(index_item(&ui, "窗口布局").is_none());
}

/// 切到英文后索引组名随之改为英文。
#[test]
fn general_index_follows_language() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    show_general(&ui, 900.0);
    select_language(Lang::En).unwrap();
    slint::platform::update_timers_and_animations();
    let english = index_item(&ui, "Window layout").is_some();
    select_language(Lang::Zh).unwrap();
    assert!(english);
}

/// 自定义尺寸页的 n 行测试数据（名称 s0…），同时给出名称列表与位置数组，按给定窗口高度打开该页。
fn show_custom_rows(ui: &AppWindow, n: usize, height: f32) {
    let names: Vec<String> = (0..n).map(|i| format!("s{i}")).collect();
    show_custom_names(ui, &names, 900.0, height);
}

/// 按给定名称设置自定义尺寸页的行、名称列表与位置数组，按给定窗口大小打开该页。
fn show_custom_names(ui: &AppWindow, names: &[String], width: f32, height: f32) {
    let rows: Vec<ShortcutRow> = names
        .iter()
        .map(|n| ShortcutRow {
            label: n.as_str().into(),
            key: "未设置".into(),
            ..Default::default()
        })
        .collect();
    ui.set_custom_rows(ModelRc::new(VecModel::from(rows)));
    let titles: Vec<slint::SharedString> = names.iter().map(|n| n.as_str().into()).collect();
    ui.set_custom_titles(ModelRc::new(VecModel::from(titles)));
    ui.set_custom_offsets(ModelRc::new(VecModel::from(vec![0.0f32; names.len()])));
    ui.window().set_size(slint::LogicalSize::new(width, height));
    ui.set_ready(true);
    ui.set_page(4);
    ui.show().unwrap();
    slint::platform::update_timers_and_animations();
}

/// 跳到靠后的尺寸后删掉它前面的一个：作废按下标记下的点击项（否则高亮会落到顶替该下标的另一项上），
/// 并把超出新底部的滚动位置收回。
#[test]
fn custom_index_resets_jump_when_earlier_row_removed() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    show_custom_rows(&ui, 40, 1600.0);
    index_item(&ui, "s38")
        .unwrap()
        .invoke_accessible_default_action();
    slint::platform::update_timers_and_animations();
    let before = ui.get_content_scroll();
    let names: Vec<String> = (0..40)
        .filter(|&i| i != 35)
        .map(|i| format!("s{i}"))
        .collect();
    show_custom_names(&ui, &names, 900.0, 1600.0);
    slint::platform::update_timers_and_animations();
    assert!(
        ui.get_content_scroll() > before,
        "{} {before}",
        ui.get_content_scroll()
    );
    let selected: Vec<String> = names
        .iter()
        .filter(|n| index_item(&ui, n).is_some_and(|e| e.accessible_item_selected() == Some(true)))
        .cloned()
        .collect();
    assert_eq!(selected.len(), 1, "{selected:?}");
    assert_ne!(selected[0], "s39");
}

/// 没有空格的长名称（如一长串字母）也换行显示：不撑宽整行，右侧索引仍在窗口内。
#[test]
fn long_unbroken_name_keeps_index_visible() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let long = "W".repeat(100);
    show_custom_names(&ui, &[long.clone(), "s1".into()], 820.0, 600.0);
    assert!(index_item(&ui, "s1").is_some());
    let text = i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, &long)
        .find(|e| e.accessible_role() == Some(i_slint_core::items::AccessibleRole::Text))
        .unwrap();
    assert!(text.size().width <= 820.0, "{:?}", text.size());
}

/// 点索引里的尺寸名称，滚到那一行并选中它。
#[test]
fn custom_index_jumps_to_size() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    show_custom_rows(&ui, 20, 600.0);
    assert_eq!(
        index_item(&ui, "s0").unwrap().accessible_item_selected(),
        Some(true)
    );
    index_item(&ui, "s6")
        .unwrap()
        .invoke_accessible_default_action();
    slint::platform::update_timers_and_animations();
    assert!(ui.get_content_scroll() < 0.0);
    assert_eq!(
        index_item(&ui, "s6").unwrap().accessible_item_selected(),
        Some(true)
    );
    assert_eq!(
        index_item(&ui, "s0").unwrap().accessible_item_selected(),
        Some(false)
    );
}

/// 只有 1 个尺寸时不显示索引。
#[test]
fn custom_index_hidden_with_one_size() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    show_custom_rows(&ui, 1, 800.0);
    assert!(index_item(&ui, "s0").is_none());
}

/// 尺寸很多、索引比可见高度长时，跳到靠后的尺寸后它在索引里仍可见。
/// （测试接口只找得到没被完全裁掉的元素：先在够高的窗口里点，再压矮窗口。）
#[test]
fn custom_index_keeps_current_visible() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    show_custom_rows(&ui, 40, 1600.0);
    index_item(&ui, "s39")
        .unwrap()
        .invoke_accessible_default_action();
    slint::platform::update_timers_and_animations();
    ui.window().set_size(slint::LogicalSize::new(900.0, 500.0));
    slint::platform::update_timers_and_animations();
    let item = index_item(&ui, "s39").expect("s39 被裁到窗口外");
    assert_eq!(item.accessible_item_selected(), Some(true));
    assert!(item.absolute_position().y + item.size().height <= 500.0);
}

/// 滚到底后删掉最后一行（行、名称、位置一起换成 39 行）：恰有一项被选中，被删的项不再出现。
#[test]
fn custom_index_survives_row_removal() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    show_custom_rows(&ui, 40, 1600.0);
    index_item(&ui, "s39")
        .unwrap()
        .invoke_accessible_default_action();
    slint::platform::update_timers_and_animations();
    show_custom_rows(&ui, 39, 1600.0);
    assert!(index_item(&ui, "s39").is_none());
    let selected = (0..39)
        .filter_map(|i| index_item(&ui, &format!("s{i}")))
        .filter(|e| e.accessible_item_selected() == Some(true))
        .count();
    assert_eq!(selected, 1);
}

/// 刷新时行被重建（同样 40 行重新设置一次）：滚动位置不变，选中项不变。
#[test]
fn custom_index_keeps_scroll_on_refresh() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    show_custom_rows(&ui, 40, 1600.0);
    index_item(&ui, "s20")
        .unwrap()
        .invoke_accessible_default_action();
    slint::platform::update_timers_and_animations();
    let scroll = ui.get_content_scroll();
    assert!(scroll < 0.0);
    show_custom_rows(&ui, 40, 1600.0);
    assert_eq!(ui.get_content_scroll(), scroll);
    assert_eq!(
        index_item(&ui, "s20").unwrap().accessible_item_selected(),
        Some(true)
    );
}

/// 导入预览：Esc 取消，回车确认。
#[test]
fn import_dialog_keys() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(8);
    ui.show().unwrap();
    let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let observed = calls.clone();
    ui.on_import_cancel(move || observed.borrow_mut().push("cancel"));
    let observed = calls.clone();
    ui.on_import_confirm(move || observed.borrow_mut().push("confirm"));
    ui.set_import_open(true);
    press_key(&ui, slint::platform::Key::Escape);
    ui.set_import_open(false);
    ui.set_import_open(true);
    press_key(&ui, slint::platform::Key::Return);
    assert_eq!(*calls.borrow(), ["cancel", "confirm"]);
}

/// 自定义尺寸编辑框与运行中应用列表：Esc 取消。
#[test]
fn edit_and_picker_dialogs_cancel_on_escape() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(4);
    ui.show().unwrap();
    let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let observed = calls.clone();
    ui.on_custom_cancel(move || observed.borrow_mut().push("custom"));
    let observed = calls.clone();
    ui.on_picker_cancel(move || observed.borrow_mut().push("picker"));
    ui.set_custom_dialog(true);
    press_key(&ui, slint::platform::Key::Escape);
    ui.set_custom_dialog(false);
    ui.set_picker_open(true);
    press_key(&ui, slint::platform::Key::Escape);
    assert_eq!(*calls.borrow(), ["custom", "picker"]);
}

/// 自定义尺寸编辑框：焦点移进输入框后按 Esc 仍能取消（按键从输入框向上传到弹层）。
#[test]
fn custom_dialog_escape_from_text_field() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(4);
    ui.show().unwrap();
    let cancelled = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed = cancelled.clone();
    ui.on_custom_cancel(move || observed.set(true));
    ui.set_custom_dialog(true);
    press_key(&ui, slint::platform::Key::Tab);
    press_key(&ui, slint::platform::Key::Escape);
    assert!(cancelled.get());
}

/// 自定义尺寸编辑框：焦点在输入框里按回车，按当前输入保存。
#[test]
fn custom_dialog_return_in_field_saves() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(4);
    ui.show().unwrap();
    let saved = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed = saved.clone();
    ui.on_custom_save(move |_| observed.set(true));
    ui.set_custom_dialog(true);
    press_key(&ui, slint::platform::Key::Tab);
    press_key(&ui, slint::platform::Key::Return);
    assert!(saved.get());
}

/// 导入预览：Tab 到按钮后按 Esc 仍取消。
#[test]
fn import_dialog_escape_after_tab() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(8);
    ui.show().unwrap();
    let cancelled = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed = cancelled.clone();
    ui.on_import_cancel(move || observed.set(true));
    ui.set_import_open(true);
    press_key(&ui, slint::platform::Key::Tab);
    press_key(&ui, slint::platform::Key::Escape);
    assert!(cancelled.get());
}

/// 运行中应用列表：方向键移动选中项、回车选择；Tab 到按钮后 Esc 仍取消。
#[test]
fn picker_keyboard_choose_and_escape() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(7);
    ui.show().unwrap();
    let app = |name: &str| AppRow {
        name: name.into(),
        id: format!("com.example.{name}").into(),
        mode: 0,
        hide: false,
    };
    ui.set_picker_apps(ModelRc::new(VecModel::from(vec![
        app("A"),
        app("B"),
        app("C"),
    ])));
    let chosen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let observed = chosen.clone();
    ui.on_picker_choose(move |i| observed.borrow_mut().push(i));
    let cancelled = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed = cancelled.clone();
    ui.on_picker_cancel(move || observed.set(true));
    ui.set_picker_open(true);
    press_key(&ui, slint::platform::Key::DownArrow);
    press_key(&ui, slint::platform::Key::Return);
    assert_eq!(*chosen.borrow(), [1]);
    ui.set_picker_open(false);
    ui.set_picker_open(true);
    press_key(&ui, slint::platform::Key::Tab);
    press_key(&ui, slint::platform::Key::Escape);
    assert!(cancelled.get());
}

/// 弹层打开期间连按 Tab，焦点不离开弹层：Esc 仍取消，方向键不切换背后的页面。
#[test]
fn dialogs_keep_keyboard_focus() {
    use slint::platform::Key;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(8);
    ui.show().unwrap();
    let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let observed = calls.clone();
    ui.on_import_cancel(move || observed.borrow_mut().push("import"));
    ui.set_import_open(true);
    for _ in 0..12 {
        press_key(&ui, Key::Tab);
        press_key(&ui, Key::DownArrow);
    }
    assert_eq!(ui.get_page(), 8);
    press_key(&ui, Key::Escape);
    ui.set_import_open(false);
    // 退出确认：同样不让焦点回到背景，Esc 取消后浮层关闭。
    nav_item(&ui, "退出 TabTile").invoke_accessible_default_action();
    for _ in 0..12 {
        press_key(&ui, Key::Tab);
        press_key(&ui, Key::UpArrow);
    }
    assert_eq!(ui.get_page(), 8);
    press_key(&ui, Key::Escape);
    assert_eq!(*calls.borrow(), ["import"]);
    assert_eq!(
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, "退出 TabTile？")
            .count(),
        0
    );
}

/// 通用页的悬停聚焦分组：各行都在；“切换桌面”一行只在 macOS（`mac` 为真）时显示；总开关关闭时其余行不能改。
#[test]
fn general_page_hover_rows() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(0);
    // 新分组在页面靠下的位置：窗口拉高到整页可见，测试才能找到这些元素。
    ui.window().set_size(slint::LogicalSize::new(900.0, 2400.0));
    ui.show().unwrap();
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "鼠标停留的窗口自动获得焦点").count(),
        1
    );
    ui.set_mac(true);
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "切换桌面后不自动聚焦").count(),
        1
    );
    ui.set_mac(false);
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "切换桌面后不自动聚焦").count(),
        0
    );
    let changed = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let observed = changed.clone();
    ui.on_hover_delay_changed(move |i| observed.borrow_mut().push(i));
    ui.set_hover_enabled(false);
    combobox(&ui, "等待时间").invoke_accessible_increment_action();
    assert!(changed.borrow().is_empty());
    ui.set_hover_enabled(true);
    combobox(&ui, "等待时间").invoke_accessible_increment_action();
    assert_eq!(*changed.borrow(), [1]);
}

/// 自动检查关闭优先于新版本，新版本优先于跳过记录，最后才显示检查时间。
#[test]
fn update_status_text_covers_each_state() {
    use tabtile_ipc::{NewVersion, UpdateStatus};
    let none = UpdateStatus::default();
    assert_eq!(
        update_status_text(Lang::Zh, false, &none, 0),
        "已关闭自动检查"
    );
    assert_eq!(update_status_text(Lang::Zh, true, &none, 0), "尚未检查");
    let checked = UpdateStatus {
        last_check: Some(1_000),
        ..Default::default()
    };
    assert_eq!(
        update_status_text(Lang::Zh, true, &checked, 1_000 + 3 * 3600 + 5),
        "已是最新版本（上次检查：3 小时前）"
    );
    assert_eq!(
        update_status_text(Lang::Zh, true, &checked, 1_000 + 2 * 60),
        "已是最新版本（上次检查：2 分钟前）"
    );
    assert_eq!(
        update_status_text(Lang::Zh, true, &checked, 1_000 + 2 * 86_400),
        "已是最新版本（上次检查：2 天前）"
    );
    assert_eq!(
        update_status_text(Lang::En, true, &checked, 1_030),
        "You're up to date (last checked just now)"
    );
    assert_eq!(
        update_status_text(Lang::Zh, true, &checked, 10),
        "已是最新版本（上次检查：刚刚）",
        "时钟回拨（上次检查晚于现在）按刚刚显示"
    );
    let skipped = UpdateStatus {
        last_check: Some(1),
        skipped: Some("1.0.1".into()),
        ..Default::default()
    };
    assert_eq!(
        update_status_text(Lang::Zh, true, &skipped, 2),
        "已跳过 1.0.1"
    );
    assert_eq!(
        update_status_text(Lang::En, true, &skipped, 2),
        "Skipped version 1.0.1"
    );
    let found = UpdateStatus {
        available: Some(NewVersion {
            version: "1.1.0".into(),
            page: "https://github.com/Jason213/TabTile/releases/tag/v1.1.0".into(),
        }),
        ..skipped
    };
    assert_eq!(
        update_status_text(Lang::Zh, false, &found, 2),
        "已关闭自动检查"
    );
    assert_eq!(
        update_status_text(Lang::Zh, true, &found, 2),
        "发现新版本 1.1.0"
    );
}

/// 点击关于页的安装按钮只发安装请求，下载链接与不可用时的按钮都打开发布页。
#[test]
fn about_update_actions_follow_availability() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::PointerEventButton;
    use std::cell::RefCell;
    use std::rc::Rc;

    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_ready(true);
    ui.set_page(2);
    ui.set_update_check(true);
    let page = "https://example.com/v1.2.0";
    ui.set_update_page(page.into());
    ui.set_update_in_app(true);
    let actions = Rc::new(RefCell::new(Vec::new()));
    let observed = actions.clone();
    ui.on_install_update(move || observed.borrow_mut().push("install".to_owned()));
    let observed = actions.clone();
    ui.on_open_link(move |url| observed.borrow_mut().push(url.to_string()));
    ui.show().unwrap();
    let click = |label: &str| {
        ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .unwrap_or_else(|| panic!("找不到{label}"))
            .mock_single_click(PointerEventButton::Left);
    };
    click("安装更新");
    assert_eq!(*actions.borrow(), ["install"]);
    click("查看下载页");
    assert_eq!(*actions.borrow(), ["install", page]);
    ui.set_update_in_app(false);
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "查看下载页").count(),
        0
    );
    click("前往下载");
    assert_eq!(*actions.borrow(), ["install", page, page]);
    ui.set_update_in_app(true);
    ui.set_update_page("".into());
    click("检查新版本");
    assert_eq!(
        actions.borrow().last().unwrap(),
        ui.get_releases_url().as_str()
    );
}

/// 常驻程序推送的版本、安装能力和开关共同决定关于页的入口。
#[test]
fn server_state_fills_update_row() {
    use tabtile_ipc::{NewVersion, UpdateStatus};
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-update-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    let _peer = listener.accept().unwrap();
    let mut app = App::new(&ui, conn, Lang::Zh);
    app.on_msg(ServerMsg::Hello {
        protocol: tabtile_ipc::PROTOCOL,
    });
    let page = "https://github.com/Jason213/TabTile/releases/tag/v1.1.0";
    let state = |update_check: bool| tabtile_ipc::State {
        lang: Lang::Zh,
        config: tabtile_core::config::to_value(&Config {
            update_check,
            ..Config::default()
        }),
        conflicts: vec![],
        paused: false,
        accessibility: Some(true),
        screen_capture: Some(true),
        login_item: LoginState::Off,
        version: String::new(),
        config_path: String::new(),
        app_names: Default::default(),
        config_notice: None,
        update: UpdateStatus {
            last_check: Some(1),
            available: Some(NewVersion {
                version: "1.1.0".into(),
                page: page.into(),
            }),
            in_app: true,
            skipped: None,
        },
        displays: Vec::new(),
        hyper: Default::default(),
        #[cfg(target_os = "macos")]
        function_key_notice: None,
    };
    app.on_msg(ServerMsg::State {
        ack: None,
        state: Box::new(state(true)),
    });
    assert!(ui.get_update_check());
    assert_eq!(ui.get_update_status(), "发现新版本 1.1.0");
    assert_eq!(ui.get_update_page(), page);
    assert!(ui.get_update_in_app());
    app.on_msg(ServerMsg::State {
        ack: None,
        state: Box::new(state(false)),
    });
    assert!(!ui.get_update_check());
    assert_eq!(ui.get_update_status(), "已关闭自动检查");
    assert_eq!(ui.get_update_page(), "");
}

/// 常驻进程状态里的悬停聚焦设置填进通用页与例外应用页。
#[test]
fn server_state_fills_hover_settings() {
    use tabtile_core::hover_focus::{HoverFocusSettings, PauseKey};
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-hover-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    let _peer = listener.accept().unwrap();
    let mut app = App::new(&ui, conn, Lang::Zh);
    app.on_msg(ServerMsg::Hello {
        protocol: tabtile_ipc::PROTOCOL,
    });
    let cfg = Config {
        hover_focus: HoverFocusSettings {
            enabled: true,
            delay_ms: 200,
            pause_key: PauseKey::Alt,
            ignored_apps: vec!["com.example.x".into()],
            ..Default::default()
        },
        ..Config::default()
    };
    app.on_msg(ServerMsg::State {
        ack: None,
        state: Box::new(tabtile_ipc::State {
            lang: Lang::Zh,
            config: tabtile_core::config::to_value(&cfg),
            conflicts: vec![],
            paused: false,
            accessibility: Some(true),
            screen_capture: Some(true),
            login_item: LoginState::Off,
            version: String::new(),
            config_path: String::new(),
            app_names: Default::default(),
            config_notice: None,
            update: Default::default(),
            displays: Vec::new(),
            hyper: Default::default(),
            #[cfg(target_os = "macos")]
            function_key_notice: None,
        }),
    });
    assert!(ui.get_hover_enabled());
    assert!(ui.get_hover_stop());
    assert_eq!(ui.get_hover_delay(), 2);
    assert_eq!(ui.get_hover_key(), 1);
    assert_eq!(ui.get_hover_ignored_rows().row_count(), 1);
}

/// 常驻进程状态里的自定义尺寸同时填进快速导航：名称列表与行数相同的位置数组。
#[test]
fn server_state_fills_custom_index() {
    use tabtile_core::custom::CustomSize;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-custom-index-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    let _peer = listener.accept().unwrap();
    let mut app = App::new(&ui, conn, Lang::Zh);
    app.on_msg(ServerMsg::Hello {
        protocol: tabtile_ipc::PROTOCOL,
    });
    let cfg = Config {
        custom_sizes: ["写作", "视频"]
            .iter()
            .map(|n| CustomSize {
                name: (*n).into(),
                width: Some(0.5),
                height: Some(1.0),
                ..Default::default()
            })
            .collect(),
        ..Config::default()
    };
    app.on_msg(ServerMsg::State {
        ack: None,
        state: Box::new(tabtile_ipc::State {
            lang: Lang::Zh,
            config: tabtile_core::config::to_value(&cfg),
            conflicts: vec![],
            paused: false,
            accessibility: Some(true),
            screen_capture: Some(true),
            login_item: LoginState::Off,
            version: String::new(),
            config_path: String::new(),
            app_names: Default::default(),
            config_notice: None,
            update: Default::default(),
            displays: Vec::new(),
            hyper: Default::default(),
            #[cfg(target_os = "macos")]
            function_key_notice: None,
        }),
    });
    let titles: Vec<String> = ui
        .get_custom_titles()
        .iter()
        .map(|t| t.to_string())
        .collect();
    assert_eq!(titles, ["写作", "视频"]);
    assert_eq!(ui.get_custom_offsets().row_count(), 2);
}

/// 很长的尺寸名称在列表里换行显示完整：标签文字高于一行。
#[test]
fn long_row_label_wraps() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let long = "视频剪辑与调色专用的超长名称".repeat(6);
    let rows = vec![ShortcutRow {
        label: long.clone().into(),
        key: "未设置".into(),
        ..Default::default()
    }];
    ui.set_custom_rows(ModelRc::new(VecModel::from(rows)));
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.set_ready(true);
    ui.set_page(4);
    ui.show().unwrap();
    slint::platform::update_timers_and_animations();
    let text = i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, &long)
        .find(|e| e.accessible_role() == Some(i_slint_core::items::AccessibleRole::Text))
        .unwrap();
    assert!(text.size().height > 30.0, "{:?}", text.size());
}

/// 常驻进程再次发来状态（行数不变）时保留已测得的行位置：刷新期间索引不会把各行都当成在顶端，
/// 高亮不丢、索引列不跳。
#[test]
fn refresh_keeps_measured_custom_offsets() {
    use tabtile_core::custom::CustomSize;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-custom-refresh-test-{}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&endpoint).unwrap();
    let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
    let _peer = listener.accept().unwrap();
    let mut app = App::new(&ui, conn, Lang::Zh);
    app.on_msg(ServerMsg::Hello {
        protocol: tabtile_ipc::PROTOCOL,
    });
    let cfg = Config {
        custom_sizes: (0..40)
            .map(|i| CustomSize {
                name: format!("s{i}"),
                width: Some(0.5),
                height: Some(1.0),
                ..Default::default()
            })
            .collect(),
        ..Config::default()
    };
    let state = || ServerMsg::State {
        ack: None,
        state: Box::new(tabtile_ipc::State {
            lang: Lang::Zh,
            config: tabtile_core::config::to_value(&cfg),
            conflicts: vec![],
            paused: false,
            accessibility: Some(true),
            screen_capture: Some(true),
            login_item: LoginState::Off,
            version: String::new(),
            config_path: String::new(),
            app_names: Default::default(),
            config_notice: None,
            update: Default::default(),
            displays: Vec::new(),
            hyper: Default::default(),
            #[cfg(target_os = "macos")]
            function_key_notice: None,
        }),
    };
    app.on_msg(state());
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.set_page(4);
    ui.show().unwrap();
    slint::platform::update_timers_and_animations();
    let measured = ui.get_custom_offsets().row_data(3).unwrap();
    assert!(measured > 0.0);
    app.on_msg(state());
    assert_eq!(ui.get_custom_offsets().row_data(3), Some(measured));
}

/// Hyper Key 设置：选项变化的分流、开启与关闭、✦ 显示、状态文字与转换提示。夹具一律用 macOS 默认绑定，
/// 不随运行平台变化（两个平台默认的转换数不同）。
mod hyper {
    use super::*;
    use tabtile_core::config::default_bindings;
    use tabtile_core::hyper::{ConvertPlan, HyperKey, HyperRelay, HyperStatus, plan_convert};
    use tabtile_core::shortcut::Shortcut;

    use crate::model::{
        HyperChange, convert_prompt, disable_hyper, enable_hyper, hyper_change,
        hyper_status_reason, hyper_status_text, kept_notice, set_hyper_relay,
    };

    fn sc(s: &str) -> Shortcut {
        s.parse().unwrap()
    }

    /// “映射被改掉”给出做得到的恢复办法：在下拉里再选一次同一项不会触发任何改动，暂停再恢复才会重新写入映射。
    #[test]
    fn mapping_lost_reason_names_a_working_fix() {
        for lang in [Lang::Zh, Lang::En] {
            let reason = hyper_status_reason(HyperStatus::MappingLost, lang);
            assert!(
                reason.contains(i18n::PAUSE.text(lang)) && reason.contains(i18n::RESUME.text(lang)),
                "{reason}"
            );
        }
    }

    /// 下拉列出大写锁定与两侧的修饰键，按平台写法显示。
    #[test]
    fn hyper_choice_labels_per_platform() {
        let labels = |windows, lang| {
            hyper_choices(windows)
                .into_iter()
                .map(|k| hyper_choice_label(k, windows).text(lang))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            labels(false, Lang::Zh),
            [
                "关闭",
                "大写锁定",
                "右 ⌘",
                "右 ⌥",
                "右 ⌃",
                "右 ⇧",
                "左 ⌘",
                "左 ⌥",
                "左 ⌃",
                "左 ⇧"
            ]
        );
        assert_eq!(
            labels(true, Lang::En),
            [
                "Off",
                "Caps Lock",
                "Right Ctrl",
                "Right Shift",
                "Left Ctrl",
                "Left Alt",
                "Left Shift",
                "Left Win"
            ]
        );
    }

    /// 选修饰键时说明它不再当普通修饰键用；大写锁定有“单独按下”一行，不写这句。
    #[test]
    fn hyper_desc_warns_for_modifiers_only() {
        for (lang, warn) in [(Lang::Zh, "另一侧"), (Lang::En, "other side")] {
            let desc = |key| hyper_desc(Some(key), false, lang);
            assert!(desc(HyperKey::LeftCmd).contains(warn));
            assert!(desc(HyperKey::RightShift).contains(warn));
            assert!(!desc(HyperKey::CapsLock).contains(warn));
        }
    }

    /// Windows 的左 Win 与左 Alt 不能笼统地说“改按另一侧”：多数键盘没有右 Win，右 Alt 在有的布局里是 AltGr。
    #[test]
    fn hyper_desc_for_windows_keys_without_a_twin() {
        for (lang, start, altgr) in [
            (Lang::Zh, "开始菜单", "AltGr"),
            (Lang::En, "Start", "AltGr"),
        ] {
            let desc = |key| hyper_desc(Some(key), true, lang);
            let win = desc(HyperKey::LeftCmd);
            assert!(win.contains(start), "{win}");
            assert!(
                !win.contains("另一侧") && !win.contains("other side"),
                "{win}"
            );
            assert!(desc(HyperKey::LeftAlt).contains(altgr));
            assert!(!desc(HyperKey::LeftCtrl).contains(altgr));
        }
    }

    /// 确认框里按 Esc 是取消这次改选，不等同第二个按钮（暂不转换 / 保持不变）：关闭时按 Esc 若等同“保持不变”，
    /// 转换记录会被清掉，之后再也换不回去。
    #[test]
    fn escape_is_not_the_second_button() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = zh_window();
        let cancelled = std::rc::Rc::new(std::cell::Cell::new(0));
        let dismissed = std::rc::Rc::new(std::cell::Cell::new(0));
        let c = cancelled.clone();
        ui.on_hyper_dialog_cancel(move || c.set(c.get() + 1));
        let d = dismissed.clone();
        ui.on_hyper_dialog_dismiss(move || d.set(d.get() + 1));
        ui.set_ready(true);
        ui.set_hyper_dialog_open(true);
        ui.show().unwrap();
        press_key(&ui, slint::platform::Key::Escape);
        assert_eq!((cancelled.get(), dismissed.get()), (0, 1));
    }

    // 确认框用的是 std-widgets 的按钮，不能指定字体，而界面字体里没有 ✦，写进按钮会显示成方块。
    #[test]
    fn dialog_buttons_carry_no_glyph() {
        for lang in [Lang::Zh, Lang::En] {
            for label in [
                i18n::HYPER_CONVERT_ALL,
                i18n::HYPER_CONVERT_SKIP,
                i18n::HYPER_REVERT,
                i18n::HYPER_KEEP,
            ] {
                let text = label.text(lang);
                assert!(!text.contains('✦'), "{text}");
            }
        }
    }

    fn mac_cfg() -> Config {
        Config {
            bindings: default_bindings(false),
            ..Default::default()
        }
    }

    fn plan_of(change: HyperChange) -> ConvertPlan {
        match change {
            HyperChange::AskConvert { plan, .. } => plan,
            other => panic!("应为 AskConvert：{other:?}"),
        }
    }

    /// 从关闭改成某个键：有可转换的快捷键时先问，没有时直接设置。
    #[test]
    fn hyper_change_asks_convert_only_when_something_converts() {
        let cfg = mac_cfg();
        let plan = plan_of(hyper_change(&cfg, Some(HyperKey::CapsLock)));
        assert_eq!(plan.changes.len(), 16);

        let mut empty = mac_cfg();
        empty.bindings.values_mut().for_each(|v| *v = None);
        assert_eq!(
            hyper_change(&empty, Some(HyperKey::CapsLock)),
            HyperChange::Set(Some(HyperKey::CapsLock))
        );
    }

    /// 已开启时换键直接设置；关闭时有转换记录才问是否换回。
    #[test]
    fn hyper_change_between_keys_and_off() {
        let mut cfg = mac_cfg();
        let plan = plan_convert(&cfg);
        enable_hyper(&mut cfg, HyperKey::CapsLock, Some(&plan)).unwrap();
        assert_eq!(
            hyper_change(&cfg, Some(HyperKey::RightCmd)),
            HyperChange::Set(Some(HyperKey::RightCmd))
        );
        assert_eq!(hyper_change(&cfg, None), HyperChange::AskRevert);

        cfg.hyper.converted.clear();
        assert_eq!(hyper_change(&cfg, None), HyperChange::Set(None));
    }

    /// 开启时一次写入键与转换；关闭时选“换回”恢复原快捷键，选“保持不变”只清空记录。
    #[test]
    fn enable_and_disable_round_trip() {
        let hyper_left = Some(sc("ctrl+alt+shift+cmd+left"));
        let mut cfg = mac_cfg();
        let plan = plan_convert(&cfg);
        enable_hyper(&mut cfg, HyperKey::CapsLock, Some(&plan)).unwrap();
        assert_eq!(cfg.hyper.key, Some(HyperKey::CapsLock));
        assert_eq!(cfg.bindings[&Action::LeftHalf], hyper_left);
        assert_eq!(cfg.hyper.converted.len(), 16);

        let mut kept = cfg.clone();
        disable_hyper(&mut cfg, true).unwrap();
        assert_eq!(cfg.bindings, default_bindings(false));
        assert_eq!(cfg.hyper.key, None);
        assert!(cfg.hyper.converted.is_empty());

        disable_hyper(&mut kept, false).unwrap();
        assert_eq!(kept.bindings[&Action::LeftHalf], hyper_left);
        assert_eq!(kept.hyper.key, None);
        assert!(kept.hyper.converted.is_empty());
    }

    /// 只在 Hyper Key 开启时把四修饰键快捷键显示成 ✦。
    #[test]
    fn rows_show_glyph_only_when_hyper_on() {
        let mut cfg = mac_cfg();
        cfg.bindings
            .insert(Action::LeftHalf, Some(sc("ctrl+alt+shift+cmd+left")));
        let left = |cfg: &Config| {
            model::binding_rows(cfg, &[], true, Lang::Zh)
                .into_iter()
                .find(|r| r.target == BindingTarget::Action(Action::LeftHalf))
                .unwrap()
        };
        let off = left(&cfg);
        assert_eq!(off.key, "⌃⌥⇧⌘←");

        cfg.hyper.key = Some(HyperKey::CapsLock);
        let on = left(&cfg);
        assert_eq!(on.key, "✦←");
        assert_eq!(on.keys, ["✦", "←"]);
    }

    /// 状态标记只写已启用 / 未生效（决定颜色），未生效的原因单独给出、显示在状态行下方。
    #[test]
    fn status_text_and_ok_flag() {
        assert_eq!(
            hyper_status_text(HyperStatus::Active, Lang::Zh),
            ("已启用".to_owned(), true)
        );
        assert_eq!(hyper_status_reason(HyperStatus::Active, Lang::Zh), "");
        assert_eq!(
            hyper_status_text(HyperStatus::MappingLost, Lang::Zh),
            ("未生效".to_owned(), false)
        );
        let reason = hyper_status_reason(HyperStatus::MappingLost, Lang::Zh);
        assert!(reason.starts_with("键位映射被其他软件改掉"), "{reason}");
    }

    /// 界面接线：从关闭选大写锁定弹出转换框（下拉停在所选项），选“全部转换”只提交一次并在状态栏列出保留项，
    /// 列表显示 ✦、出现状态、“单独按下”与“中转键”（仅 macOS）几行；改回关闭弹出换回框，选“换回”恢复原快捷键。
    #[test]
    fn dialog_flow_converts_and_reverts() {
        use i_slint_backend_testing::ElementHandle;
        i_slint_backend_testing::init_no_event_loop();
        let ui = zh_window();
        let endpoint = tabtile_ipc::endpoint_for(Path::new(&format!(
            "settings-hyper-test-{}",
            std::process::id()
        )));
        let listener = tabtile_ipc::listen(&endpoint).unwrap();
        let conn = conn::start(&endpoint, |_| {}, || {}).unwrap();
        // 对端把收到的消息读掉：每次提交都发一份完整配置，不读的话套接字缓冲区写满后发送会卡住。
        let (_tx, mut rx) = listener.accept().unwrap();
        std::thread::spawn(move || while let Ok(Some(_)) = rx.recv::<ClientMsg>() {});
        let mut app = App::new(&ui, conn, Lang::Zh);
        app.on_msg(ServerMsg::Hello {
            protocol: tabtile_ipc::PROTOCOL,
        });
        app.on_msg(ServerMsg::State {
            ack: None,
            state: Box::new(tabtile_ipc::State {
                lang: Lang::Zh,
                config: tabtile_core::config::to_value(&mac_cfg()),
                conflicts: vec![],
                paused: false,
                accessibility: Some(true),
                screen_capture: Some(true),
                login_item: LoginState::Off,
                version: String::new(),
                config_path: String::new(),
                app_names: Default::default(),
                config_notice: None,
                update: Default::default(),
                displays: Vec::new(),
                hyper: HyperStatus::Active,
                #[cfg(target_os = "macos")]
                function_key_notice: None,
            }),
        });
        assert_eq!(ui.get_hyper_index(), 0);
        assert!(!ui.get_hyper().show_status);
        assert!(!ui.get_hyper_dialog_open());

        // Esc 取消开启：仍是关闭，下拉回到“关闭”。
        app.select_hyper(1);
        let seq = app.model.seq;
        app.dismiss_hyper();
        assert!(!ui.get_hyper_dialog_open());
        assert_eq!(app.model.seq, seq, "取消不提交");
        assert_eq!(app.model.cfg.hyper.key, None);
        assert_eq!(ui.get_hyper_index(), 0);

        app.select_hyper(1);
        assert!(ui.get_hyper_dialog_open());
        assert_eq!(ui.get_hyper_index(), 1, "确认框打开期间下拉停在所选项");
        assert!(ui.get_hyper_dialog().text.contains("16"));
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, "全部转换").count(),
            1
        );
        let seq = app.model.seq;
        app.answer_hyper(true);
        assert!(!ui.get_hyper_dialog_open());
        assert_eq!(app.model.seq, seq + 1, "设键与转换只提交一次");
        assert_eq!(app.model.cfg.hyper.key, Some(HyperKey::CapsLock));
        assert_eq!(app.model.cfg.hyper.converted.len(), 16);
        let notice = app.model.notice.clone().unwrap();
        assert!(
            notice.contains(Action::NextDisplay.label(Lang::Zh)),
            "{notice}"
        );
        let row = ui.get_hyper();
        assert!(row.show_status && row.ok && row.show_tap);
        assert_eq!(row.status, "已启用");
        let left = if cfg!(windows) { "✦+Left" } else { "✦←" };
        assert!(ui.get_binding_rows().iter().any(|r| r.key.as_str() == left));

        // 中转键行只在 macOS 显示：可选 F17–F20，默认停在 F20，改选后写入配置。
        assert_eq!(row.show_relay, !cfg!(windows));
        assert_eq!(row.relay_label, "中转键");
        let relays: Vec<String> = ui
            .get_hyper_relay_choices()
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(relays, ["F17", "F18", "F19", "F20"]);
        assert_eq!(ui.get_hyper_relay_index(), 3);
        app.edit(|c| set_hyper_relay(c, HyperRelay::F17));
        assert_eq!(app.model.cfg.hyper.relay, HyperRelay::F17);
        assert_eq!(ui.get_hyper_relay_index(), 0);

        // Esc 取消关闭：键、快捷键与转换记录都不变，下拉回到“大写锁定”。
        app.select_hyper(0);
        let (seq, bindings) = (app.model.seq, app.model.cfg.bindings.clone());
        app.dismiss_hyper();
        assert!(!ui.get_hyper_dialog_open());
        assert_eq!(app.model.seq, seq, "取消不提交");
        assert_eq!(app.model.cfg.hyper.key, Some(HyperKey::CapsLock));
        assert_eq!(app.model.cfg.hyper.converted.len(), 16);
        assert_eq!(app.model.cfg.bindings, bindings);
        assert_eq!(ui.get_hyper_index(), 1);

        app.select_hyper(0);
        assert!(ui.get_hyper_dialog_open());
        assert_eq!(ui.get_hyper_index(), 0);
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, "换回").count(),
            1
        );
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, "保持不变").count(),
            1
        );
        app.answer_hyper(true);
        assert!(!ui.get_hyper_dialog_open());
        assert_eq!(app.model.cfg.hyper.key, None);
        assert_eq!(app.model.cfg.bindings, default_bindings(false));
        assert!(!ui.get_hyper().show_tap);
        assert!(!ui.get_hyper().show_relay);
    }

    /// 转换提示写明转换数、保留数和保留项名称；没有保留项时不提撞车，也没有转换后的提示。
    #[test]
    fn convert_prompt_lists_kept() {
        let cfg = mac_cfg();
        let plan = plan_convert(&cfg);
        let prompt = convert_prompt(&plan, &cfg, true, Lang::Zh);
        assert!(prompt.contains("16"), "{prompt}");
        assert!(prompt.contains('2'), "{prompt}");
        assert!(
            prompt.contains(Action::NextDisplay.label(Lang::Zh)),
            "{prompt}"
        );
        assert!(prompt.contains("⌃⌥⌘→"), "{prompt}");
        let notice = kept_notice(&plan, &cfg, Lang::Zh).unwrap();
        assert!(
            notice.contains(Action::PreviousDisplay.label(Lang::Zh)),
            "{notice}"
        );

        let mut clear = mac_cfg();
        clear.bindings.insert(Action::NextDisplay, None);
        clear.bindings.insert(Action::PreviousDisplay, None);
        let plan = plan_convert(&clear);
        assert!(plan.kept.is_empty());
        let prompt = convert_prompt(&plan, &clear, true, Lang::Zh);
        assert!(!prompt.contains("撞上"), "{prompt}");
        assert_eq!(kept_notice(&plan, &clear, Lang::Zh), None);
    }
}

/// 临时连接只给设置窗口提供握手上下文，不会启动或连接常驻程序。
fn mismatch_app(ui: &AppWindow, name: &str, lang: Lang) -> App {
    let ep = tabtile_ipc::endpoint_for(Path::new(&format!(
        "settings-mismatch-{}-{name}",
        std::process::id()
    )));
    let listener = tabtile_ipc::listen(&ep).unwrap();
    let conn = conn::start(&ep, |_| {}, || {}).unwrap();
    let _peer = listener.accept().unwrap();
    App::new(ui, conn, lang)
}

/// 非握手消息和包外运行仍只提示重新安装，后续消息不能改变第一次握手的判断。
#[test]
fn mismatch_without_reopen_keeps_close_only() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    for (name, first) in [
        ("non-hello", ServerMsg::Raise { page: None }),
        (
            "unbundled",
            ServerMsg::Hello {
                protocol: tabtile_ipc::PROTOCOL + 1,
            },
        ),
    ] {
        let ui = zh_window();
        ui.set_mac(cfg!(target_os = "macos"));
        let mut app = mismatch_app(&ui, name, Lang::Zh);
        #[cfg(target_os = "macos")]
        if name == "non-hello" {
            app.bundle = Some("/tmp/TabTile.app".into());
        }
        app.on_msg(first);
        app.on_msg(ServerMsg::Hello { protocol: 4 });
        ui.show().unwrap();
        assert_eq!(
            ui.get_fatal(),
            "设置程序与 TabTile 版本不一致，请重新安装。"
        );
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, "关闭").count(),
            1
        );
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, "退出并重新打开").count(),
            0
        );
    }
}

/// 普通断连关闭设置；重开期间旧连接断开不能中止后台操作，只有新端确认才能退出。
#[cfg(target_os = "macos")]
#[test]
fn disconnect_waits_for_reopen_result() {
    use std::cell::Cell;
    use std::rc::Rc;
    i_slint_backend_testing::init_no_event_loop();
    let ui = zh_window();
    ui.set_mac(true);
    let mut app = mismatch_app(&ui, "disconnect", Lang::Zh);
    let closed = Rc::new(Cell::new(false));
    let observed = closed.clone();
    ui.on_quit(move || observed.set(true));
    app.on_close();
    assert!(closed.replace(false));
    app.bundle = Some("/tmp/TabTile.app".into());
    app.on_msg(ServerMsg::Hello { protocol: 5 });
    assert_eq!(
        ui.get_fatal(),
        "TabTile 已更新，但旧版本还在运行。退出并重新打开后，就能使用设置。"
    );
    assert_eq!(
        app.begin_reopen(),
        Some((5, PathBuf::from("/tmp/TabTile.app")))
    );
    app.on_close();
    assert!(!closed.get());
    app.finish_reopen(Ok(()));
    assert!(closed.get());
}

/// 最小宽度下长英文必须换行且不能挤出窗口；只接受一次重开，失败后允许手动关闭。
#[cfg(target_os = "macos")]
#[test]
fn reopen_buttons_and_english_at_minimum_width() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::PointerEventButton;
    use std::cell::Cell;
    use std::rc::Rc;
    i_slint_backend_testing::init_no_event_loop();
    for (name, failure, message) in [
        (
            "quit",
            reopen::Failure::DidNotQuit,
            "The old version did not quit. Close this window, quit TabTile in Activity Monitor, then open it again.",
        ),
        (
            "open",
            reopen::Failure::DidNotOpen,
            "The old version quit, but the new one did not open. Close this window, then open TabTile from Applications.",
        ),
    ] {
        let ui = new_window().unwrap();
        select_language(Lang::En).unwrap();
        ui.set_mac(true);
        let mut app = mismatch_app(&ui, name, Lang::En);
        app.bundle = Some("/tmp/TabTile.app".into());
        app.on_msg(ServerMsg::Hello { protocol: 5 });
        let app = Rc::new(RefCell::new(app));
        let calls = Rc::new(Cell::new(0));
        let observed = calls.clone();
        let target = app.clone();
        ui.on_reopen(move || {
            observed.set(observed.get() + 1);
            assert!(target.borrow_mut().begin_reopen().is_some());
        });
        let closed = Rc::new(Cell::new(false));
        let observed = closed.clone();
        ui.on_quit(move || observed.set(true));
        ui.window().set_size(slint::LogicalSize::new(760.0, 590.0));
        ui.show().unwrap();
        let element = |label: &str| {
            ElementHandle::find_by_accessible_label(&ui, label)
                .next()
                .unwrap_or_else(|| panic!("找不到 {label}"))
        };
        let check_text = |label: &str| {
            slint::platform::update_timers_and_animations();
            let text = element(label);
            let (at, size) = (text.absolute_position(), text.size());
            assert!(
                at.x >= 0.0 && at.x + size.width <= 760.0,
                "{label} {at:?} {size:?}"
            );
            assert!(
                at.y >= 0.0 && size.height > 30.0 && at.y + size.height <= 590.0,
                "{label} {at:?} {size:?}"
            );
            assert!(at.y + size.height <= element("Close").absolute_position().y);
        };
        check_text(
            "TabTile was updated, but the old version is still running. Quit and reopen it to use Settings.",
        );
        let button = element("Quit and Reopen");
        let close = element("Close");
        assert!(close.absolute_position().x + close.size().width <= button.absolute_position().x);
        assert!(button.absolute_position().x + button.size().width <= 760.0);
        assert!(button.absolute_position().y + button.size().height <= 590.0);
        button.mock_single_click(PointerEventButton::Left);
        assert_eq!(ui.get_fatal(), "Reopening TabTile…");
        for label in ["Close", "Quit and Reopen"] {
            let disabled = element(label);
            assert_eq!(disabled.accessible_enabled(), Some(false));
            disabled.mock_single_click(PointerEventButton::Left);
        }
        assert_eq!(calls.get(), 1);
        assert!(!closed.get());
        app.borrow().finish_reopen(Err(failure));
        app.borrow().on_close();
        assert!(!closed.get());
        check_text(message);
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, "Quit and Reopen").count(),
            0
        );
        element("Close").mock_single_click(PointerEventButton::Left);
        assert!(closed.get());
    }
}
