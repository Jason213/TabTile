//! 菜单栏（macOS）与托盘（Windows）菜单的内容。

use tabtile_core::action::{Action, Category, Command};
use tabtile_core::config::Config;
use tabtile_core::shortcut::Shortcut;
use tabtile_platform::MenuItem;

use tabtile_core::i18n;

use crate::state::{AppState, command_name, hotkey_id};

/// 暂停/恢复全部快捷键。
pub const MENU_PAUSE: u32 = 900;
/// 退出程序。
pub const MENU_QUIT: u32 = 901;
/// 打开日志目录。
pub const MENU_LOGS: u32 = 902;
/// 显示“关于 TabTile”。
pub const MENU_ABOUT: u32 = 903;
/// 打开系统设置的屏幕录制面板（缩略图需要权限时出现）。
pub const MENU_SCREEN_CAPTURE: u32 = 904;
/// 打开设置窗口。
pub const MENU_SETTINGS: u32 = 905;
/// 发现新版本：打开更新窗口或发布页。
pub const MENU_UPDATE: u32 = 906;

/// 生成菜单，默认首项为“设置…”。`mac` 决定快捷键标签的写法；`trusted` 为假时在顶部提示授权；
/// `capture_blocked` 为真时在“未生效的快捷键”之后提示缩略图需要屏幕录制权限，点开系统设置的对应面板；
/// `update` 为新版本号（不含 `v`）时，首项按 `in_app` 提示安装或下载。
pub fn build(
    cfg: &Config,
    state: &AppState,
    mac: bool,
    trusted: bool,
    capture_blocked: bool,
    update: Option<&str>,
    in_app: bool,
) -> Vec<MenuItem> {
    let lang = state.lang;
    let item = |id: u32, label: String, enabled: bool| MenuItem::Command {
        id,
        label,
        enabled,
        key: None,
    };
    let hyper = cfg.hyper.key.is_some();
    let entry = |cmd: Command, sc: Option<Shortcut>| {
        let name = command_name(cmd, cfg, lang);
        let label = match sc {
            Some(sc) => format!("{name}\t{}", sc.label_as(mac, hyper)),
            None => name,
        };
        item(hotkey_id(cmd), label, true)
    };
    // 打开设置的惯用按键：macOS 菜单打开时按 ⌘,；Windows 托盘菜单打开时按访问键 S。
    let settings = if mac {
        MenuItem::Command {
            id: MENU_SETTINGS,
            label: i18n::MAC_SETTINGS.text(lang).into(),
            enabled: true,
            key: Some(','),
        }
    } else {
        item(MENU_SETTINGS, i18n::WIN_SETTINGS.text(lang).into(), true)
    };
    let mut items = Vec::new();
    if let Some(version) = update {
        let label = if in_app {
            lang.update_install_menu(version)
        } else {
            lang.update_menu(version)
        };
        items.push(item(MENU_UPDATE, label, true));
        items.push(MenuItem::Separator);
    }
    items.extend([settings, MenuItem::Separator]);
    if !trusted {
        items.push(item(0, i18n::AX_REQUIRED.text(lang).into(), false));
        items.push(MenuItem::Separator);
    }
    let mut categories: Vec<Category> = Vec::new();
    for a in Action::ALL {
        if !categories.contains(&a.category()) {
            categories.push(a.category());
        }
    }
    for c in categories {
        let mut sub: Vec<MenuItem> = Action::ALL
            .iter()
            .filter(|a| a.category() == c)
            .map(|a| entry(Command::Action(*a), cfg.bindings.get(a).copied().flatten()))
            .collect();
        // “显示器”类在下一块、上一块之后列出已录了快捷键的“移到第 N 块显示器”。
        if c == Category::Displays {
            sub.extend(
                cfg.display_shortcuts
                    .iter()
                    .enumerate()
                    .filter_map(|(i, s)| Some(entry(Command::Display(i), Some((*s)?)))),
            );
        }
        items.push(MenuItem::Submenu {
            label: c.label(lang).into(),
            items: sub,
        });
    }
    if !cfg.custom_sizes.is_empty() {
        let sub = cfg
            .custom_sizes
            .iter()
            .enumerate()
            .map(|(i, c)| entry(Command::Custom(i), c.shortcut))
            .collect();
        items.push(MenuItem::Submenu {
            label: i18n::CUSTOM.text(lang).into(),
            items: sub,
        });
    }
    items.push(MenuItem::Separator);
    let pause = if state.paused {
        i18n::RESUME.text(lang)
    } else {
        i18n::PAUSE.text(lang)
    };
    items.push(item(MENU_PAUSE, pause.into(), true));
    let total = state.conflicts.len() + state.switcher_conflicts.len();
    if total > 0 {
        let layout = state.conflicts.iter().map(|c| {
            item(
                0,
                lang.conflict_item(
                    &command_name(c.cmd, cfg, lang),
                    &c.shortcut.label_as(mac, hyper),
                    c.reason.get(lang),
                ),
                false,
            )
        });
        let switcher = state.switcher_conflicts.iter().map(|c| {
            item(
                0,
                lang.conflict_item(
                    &lang.switcher_set_name(c.set),
                    &c.shortcut.label_as(mac, hyper),
                    c.reason.get(lang),
                ),
                false,
            )
        });
        items.push(MenuItem::Submenu {
            label: lang.conflicts_count(total),
            items: layout.chain(switcher).collect(),
        });
    }
    if capture_blocked {
        items.push(item(
            MENU_SCREEN_CAPTURE,
            i18n::CAPTURE_REQUIRED.text(lang).into(),
            true,
        ));
    }
    items.push(item(MENU_LOGS, i18n::LOG_FOLDER.text(lang).into(), true));
    items.push(item(MENU_ABOUT, i18n::ABOUT.text(lang).into(), true));
    items.push(MenuItem::Separator);
    items.push(item(MENU_QUIT, i18n::QUIT.text(lang).into(), true));
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Conflict;
    use tabtile_core::action::{Action, Command};

    fn labels(items: &[MenuItem]) -> Vec<String> {
        items
            .iter()
            .filter_map(|i| match i {
                MenuItem::Command { label, .. } | MenuItem::Submenu { label, .. } => {
                    Some(label.clone())
                }
                MenuItem::Separator => None,
            })
            .collect()
    }

    /// Hyper Key 开启时四修饰键快捷键在菜单里显示为 ✦，关闭时照旧列出修饰键。
    #[test]
    fn menu_shows_hyper_glyph() {
        let mut cfg = Config::default();
        cfg.bindings.insert(
            Action::LeftHalf,
            Some("ctrl+alt+shift+cmd+left".parse().unwrap()),
        );
        let st = AppState::new();
        let has = |cfg: &Config, want: &str| {
            fn all(items: &[MenuItem], out: &mut Vec<String>) {
                for i in items {
                    match i {
                        MenuItem::Command { label, .. } => out.push(label.clone()),
                        MenuItem::Submenu { items, .. } => all(items, out),
                        MenuItem::Separator => {}
                    }
                }
            }
            let mut out = Vec::new();
            all(&build(cfg, &st, true, true, false, None, false), &mut out);
            out.iter().any(|l| l == want)
        };
        assert!(has(&cfg, "左半\t⌃⌥⇧⌘←"));
        cfg.hyper.key = Some(tabtile_core::hyper::HyperKey::CapsLock);
        assert!(has(&cfg, "左半\t✦←"));
    }

    /// 同时检查两个平台的一级菜单及嵌套动作，配置名称作为用户数据保留。
    #[test]
    fn menu_in_english() {
        fn collect(items: &[MenuItem], out: &mut Vec<String>) {
            for i in items {
                match i {
                    MenuItem::Command { label, .. } => {
                        out.push(label.split('\t').next().unwrap().to_owned())
                    }
                    MenuItem::Submenu { label, items } => {
                        out.push(label.clone());
                        collect(items, out);
                    }
                    MenuItem::Separator => {}
                }
            }
        }
        let cfg = Config::default();
        let mut st = AppState::new();
        st.lang = tabtile_core::i18n::Lang::En;
        for (mac, first) in [(true, "Settings…"), (false, "&Settings…")] {
            let mut actual = Vec::new();
            collect(
                &build(&cfg, &st, mac, true, false, None, false),
                &mut actual,
            );
            for name in [
                first,
                "Pause All Shortcuts",
                "Open Log Folder",
                "About TabTile",
                "Quit TabTile",
                "Halves",
                "Left Half",
            ] {
                assert!(actual.iter().any(|s| s == name), "{name}: {actual:?}");
            }
            assert!(
                actual
                    .iter()
                    .all(|s| !s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)))
            );
        }
        let named = Config {
            custom_sizes: vec![tabtile_core::custom::CustomSize {
                name: "自定义 1".into(),
                ..Default::default()
            }],
            ..cfg.clone()
        };
        let mut actual = Vec::new();
        collect(
            &build(&named, &st, true, true, false, None, false),
            &mut actual,
        );
        assert!(actual.iter().any(|s| s == "Custom"));
        assert!(actual.iter().any(|s| s == "自定义 1"));
        st.paused = true;
        assert!(
            labels(&build(&cfg, &st, true, true, false, None, false))
                .contains(&"Resume All Shortcuts".to_owned())
        );
    }

    /// 发现新版时下载入口排在设置之前，没有新版时不留空项。
    #[test]
    fn update_item_comes_first() {
        let (cfg, st) = (Config::default(), AppState::new());
        let items = build(&cfg, &st, true, true, false, Some("1.1.0"), false);
        assert!(matches!(
            &items[0],
            MenuItem::Command { id: MENU_UPDATE, label, enabled: true, .. }
                if label == "发现新版本 1.1.0，前往下载…"
        ));
        assert!(matches!(items[1], MenuItem::Separator));
        let none = build(&cfg, &st, true, true, false, None, false);
        assert!(!none.iter().any(|i| matches!(
            i,
            MenuItem::Command {
                id: MENU_UPDATE,
                ..
            }
        )));
    }

    /// 不显示更新入口时，设置项仍保留对应平台的快捷方式。
    #[test]
    fn settings_item_has_platform_shortcut() {
        let cfg = Config::default();
        let st = AppState::new();
        // macOS：菜单打开时按 ⌘, 打开设置（菜单栏应用的惯例，不注册成全局快捷键）。
        assert_eq!(
            build(&cfg, &st, true, true, false, None, false)[0],
            MenuItem::Command {
                id: MENU_SETTINGS,
                label: "设置…".into(),
                enabled: true,
                key: Some(','),
            }
        );
        // Windows：托盘菜单打开时按访问键 S。
        assert_eq!(
            build(&cfg, &st, false, true, false, None, false)[0],
            MenuItem::Command {
                id: MENU_SETTINGS,
                label: "设置(&S)…".into(),
                enabled: true,
                key: None,
            }
        );
    }

    /// 缩略图受限时才提供通往屏幕录制权限的菜单项。
    #[test]
    fn menu_shows_screen_capture_notice() {
        let cfg = Config::default();
        let st = AppState::new();
        let notice = |items: &[MenuItem]| {
            items.iter().find_map(|i| match i {
                MenuItem::Command {
                    id, label, enabled, ..
                } if label.starts_with("缩略图需要屏幕录制权限") => {
                    Some((*id, *enabled))
                }
                _ => None,
            })
        };
        assert_eq!(
            notice(&build(&cfg, &st, true, true, true, None, false)),
            Some((MENU_SCREEN_CAPTURE, true))
        );
        assert_eq!(
            notice(&build(&cfg, &st, true, true, false, None, false)),
            None
        );
    }

    /// “显示器”子菜单在下一块、上一块之后列出已录了快捷键的“移到第 N 块显示器”，没录的不列。
    #[test]
    fn menu_lists_configured_displays() {
        let cfg = Config {
            display_shortcuts: vec![None, None, Some("ctrl+alt+shift+3".parse().unwrap())],
            ..Config::default()
        };
        let st = AppState::new();
        let items = build(&cfg, &st, true, true, false, None, false);
        let sub = items
            .iter()
            .find_map(|i| match i {
                MenuItem::Submenu { label, items } if label == "显示器" => Some(items),
                _ => None,
            })
            .expect("显示器子菜单");
        assert!(matches!(
            sub.last(),
            Some(MenuItem::Command { id: 502, label, .. }) if label.starts_with("移到第 3 块显示器\t")
        ));
        assert!(
            !sub.iter()
                .any(|i| matches!(i, MenuItem::Command { id: 500, .. }))
        );
    }

    /// 无更新时菜单的分组、授权提示与常用命令维持原有顺序。
    #[test]
    fn menu_structure() {
        let cfg = Config::default();
        let mut st = AppState::new();
        let items = build(&cfg, &st, true, true, false, None, false);
        assert_eq!(
            items
                .iter()
                .filter(|i| matches!(i, MenuItem::Submenu { .. }))
                .count(),
            10
        );
        assert_eq!(
            items[..2],
            [
                MenuItem::Command {
                    id: MENU_SETTINGS,
                    label: "设置…".into(),
                    enabled: true,
                    key: Some(','),
                },
                MenuItem::Separator
            ]
        );
        let MenuItem::Submenu {
            label,
            items: halves,
        } = &items[2]
        else {
            panic!("“设置…”与分隔线之后应为分类子菜单")
        };
        assert_eq!(label, "半屏");
        assert_eq!(
            halves[0],
            MenuItem::Command {
                id: 1,
                label: format!(
                    "左半\t{}",
                    cfg.bindings[&Action::LeftHalf]
                        .expect("左半有默认快捷键")
                        .label(true)
                ),
                enabled: true,
                key: None,
            }
        );
        let logs = MenuItem::Command {
            id: MENU_LOGS,
            label: "打开日志目录".into(),
            enabled: true,
            key: None,
        };
        let about = MenuItem::Command {
            id: MENU_ABOUT,
            label: "关于 TabTile".into(),
            enabled: true,
            key: None,
        };
        // “关于”紧跟在“打开日志目录”之后。
        let at = items
            .iter()
            .position(|i| *i == logs)
            .expect("有打开日志目录");
        assert_eq!(items.get(at + 1), Some(&about));
        assert!(labels(&items).contains(&"暂停全部快捷键".to_owned()));
        st.paused = true;
        st.conflicts.push(Conflict {
            cmd: Command::Action(Action::LeftHalf),
            shortcut: "ctrl+alt+left".parse().unwrap(),
            reason: i18n::Localized::render(|lang| i18n::OCCUPIED.text(lang).into()),
        });
        let items = build(&cfg, &st, true, false, false, None, false);
        assert_eq!(
            items[2],
            MenuItem::Command {
                id: 0,
                label: "需要辅助功能权限（系统设置 › 隐私与安全性 › 辅助功能）".into(),
                enabled: false,
                key: None,
            }
        );
        let l = labels(&items);
        assert!(l.contains(&"恢复全部快捷键".to_owned()));
        assert!(l.contains(&"未生效的快捷键（1）".to_owned()));
        assert_eq!(
            items.last(),
            Some(&MenuItem::Command {
                id: MENU_QUIT,
                label: "退出 TabTile".into(),
                enabled: true,
                key: None,
            })
        );
    }
}
