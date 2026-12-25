//! 配置：带版本号的 JSON，读入时逐字段校验并收集警告，写出时先写临时文件再重命名。
//!
//! 读入规则：缺少的字段取默认值；单个条目不合法时记警告并回退或丢弃该条目，其余照常；
//! 文件不是合法 JSON 或版本高于本程序支持的版本时，整份配置用默认值（`LoadSource::Unreadable`），且不改写原文件。

use std::collections::{BTreeMap, HashSet};
use std::io::Write as _;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::action::Action;
use crate::custom::{CustomSize, Position, TargetDisplay};
use crate::drag::{DragSettings, default_drag, mods_text, parse_mods};
use crate::function_keys::Rule;
use crate::hover_focus::{DELAYS_MS, HoverFocusSettings, PauseKey};
use crate::hyper::{Converted, HyperKey, HyperRelay, HyperSettings, TapAction};
use crate::i18n::{self, Lang, Localized};
use crate::layout::{LayoutSettings, RepeatMode};
use crate::shortcut::Shortcut;
use crate::switcher::{
    AppScope, DesktopScope, Exception, NoIntercept, OnRelease, Order, OverlayPosition, Placement,
    ScreenScope, Style, SwitcherConfig, SwitcherSet,
};

/// 当前配置版本。
pub const CONFIG_VERSION: u32 = 1;

/// 保存到配置文件的界面语言偏好。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Language {
    #[default]
    System,
    ZhHans,
    En,
}

const LANGUAGES: &[(&str, Language)] = &[
    ("system", Language::System),
    ("zh-Hans", Language::ZhHans),
    ("en", Language::En),
];

/// 完整配置。
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub version: u32,
    /// 缺省时跟随系统的首选语言。
    pub language: Language,
    pub layout: LayoutSettings,
    pub bindings: BTreeMap<Action, Option<Shortcut>>,
    /// macOS 按前台应用生效，其他平台保留配置但不应用。
    pub function_keys: Vec<Rule>,
    pub custom_sizes: Vec<CustomSize>,
    /// “移到第 i 块显示器”的快捷键，下标即序号（0 基），`None` 为未绑定；末尾不留 `None`。
    pub display_shortcuts: Vec<Option<Shortcut>>,
    pub ignored_apps: Vec<String>,
    pub switcher: SwitcherConfig,
    /// 例外应用；默认值按运行平台不同（`default_exceptions`）。
    pub exceptions: Vec<Exception>,
    /// 是否显示菜单栏（托盘）图标；隐藏后再次打开 TabTile 进入设置。
    pub menu_icon: bool,
    /// 按住修饰键用鼠标移动 / 调整窗口。
    pub mouse_drag: DragSettings,
    /// 鼠标悬停聚焦。
    pub hover_focus: HoverFocusSettings,
    /// 是否每天自动向 GitHub 检查一次新版本。
    pub update_check: bool,
    /// Hyper Key。
    pub hyper: HyperSettings,
}

impl Default for Config {
    /// 默认配置：间隙 0、间隙作用于屏幕边缘、连按循环尺寸、按平台区分的默认快捷键。
    fn default() -> Self {
        Config {
            version: CONFIG_VERSION,
            language: Language::System,
            layout: LayoutSettings {
                gap: 0.0,
                gap_outer: true,
                repeat_mode: RepeatMode::CycleSize,
            },
            bindings: default_bindings(cfg!(windows)),
            function_keys: Vec::new(),
            custom_sizes: Vec::new(),
            display_shortcuts: Vec::new(),
            ignored_apps: Vec::new(),
            switcher: default_switcher(),
            exceptions: default_exceptions(cfg!(windows)),
            menu_icon: true,
            mouse_drag: default_drag(cfg!(windows)),
            hover_focus: HoverFocusSettings::default(),
            update_check: true,
            hyper: HyperSettings::default(),
        }
    }
}

/// 切换器的默认设置（两个平台相同，⌘ 在 Windows 上即 Win 键）：
/// 第一套 ⌘Tab 列出全部应用；第二套 ⌥Tab 列出全部应用、只列切换器所在屏幕、不列没有窗口的应用；
/// 第三套 ⌘` 只列当前应用。样式都用应用图标（不需要屏幕录制权限）。
pub fn default_switcher() -> SwitcherConfig {
    let set = |shortcut: &str, apps, screens, windowless| SwitcherSet {
        shortcut: shortcut.parse().expect("默认快捷键合法"),
        apps,
        screens,
        desktops: DesktopScope::All,
        minimized: Placement::Show,
        hidden: Placement::Show,
        fullscreen: Placement::Show,
        windowless,
        order: Order::Recent,
        style: Style::Icons,
        on_release: OnRelease::Switch,
        show_hints: true,
        group_by_app: false,
        browser_tabs: true,
    };
    SwitcherConfig {
        position: OverlayPosition::MouseScreen,
        show_delay_ms: 0,
        sets: vec![
            set("cmd+tab", AppScope::All, ScreenScope::All, Placement::End),
            set(
                "alt+tab",
                AppScope::All,
                ScreenScope::SwitcherScreen,
                Placement::Hide,
            ),
            set(
                "cmd+grave",
                AppScope::Current,
                ScreenScope::All,
                Placement::End,
            ),
        ],
    }
}

/// 默认例外应用：常见虚拟机与远程桌面，全屏时不拦截切换快捷键。
pub fn default_exceptions(windows: bool) -> Vec<Exception> {
    let apps: &[&str] = if windows {
        &[
            "vmware.exe",
            "vmconnect.exe",
            "virtualboxvm.exe",
            "mstsc.exe",
            "msrdc.exe",
        ]
    } else {
        &[
            // Parallels：Windows 等虚拟机的窗口属于控制台进程，macOS 虚拟机（Apple 虚拟化框架）的窗口属于 macvm 进程。
            "com.parallels.desktop.console",
            "com.parallels.macvm",
            "com.vmware.fusion",
            "com.utmapp.UTM",
            "org.virtualbox.app.VirtualBoxVM",
            "com.microsoft.rdc.macos",
            "com.apple.ScreenSharing",
        ]
    };
    apps.iter()
        .map(|a| Exception {
            app: (*a).to_owned(),
            hide: false,
            no_intercept: NoIntercept::Fullscreen,
        })
        .collect()
}

/// 显示延迟上限（毫秒，实现选择）。
const MAX_SHOW_DELAY_MS: u64 = 2000;

const POSITIONS: &[(&str, OverlayPosition)] = &[
    ("mouse_screen", OverlayPosition::MouseScreen),
    (
        "focused_window_screen",
        OverlayPosition::FocusedWindowScreen,
    ),
    ("primary_screen", OverlayPosition::PrimaryScreen),
];
const APP_SCOPES: &[(&str, AppScope)] = &[
    ("all", AppScope::All),
    ("current", AppScope::Current),
    ("others", AppScope::Others),
];
const SCREEN_SCOPES: &[(&str, ScreenScope)] = &[
    ("all", ScreenScope::All),
    ("switcher_screen", ScreenScope::SwitcherScreen),
];
const DESKTOP_SCOPES: &[(&str, DesktopScope)] = &[
    ("all", DesktopScope::All),
    ("current", DesktopScope::Current),
];
const PLACEMENTS: &[(&str, Placement)] = &[
    ("show", Placement::Show),
    ("end", Placement::End),
    ("hide", Placement::Hide),
];
const ORDERS: &[(&str, Order)] = &[
    ("recent", Order::Recent),
    ("created", Order::Created),
    ("name", Order::Name),
];
const STYLES: &[(&str, Style)] = &[
    ("icons", Style::Icons),
    ("thumbnails", Style::Thumbnails),
    ("list", Style::List),
];
const ON_RELEASE: &[(&str, OnRelease)] = &[
    ("switch", OnRelease::Switch),
    ("keep_open", OnRelease::KeepOpen),
];
const NO_INTERCEPT: &[(&str, NoIntercept)] = &[
    ("never", NoIntercept::Never),
    ("frontmost", NoIntercept::Frontmost),
    ("fullscreen", NoIntercept::Fullscreen),
];

/// 取对象 `m` 的枚举字段 `key`：缺失时用 `default`；取值不在 `table` 里时用 `default` 并记警告（`path` 为警告里的字段路径）。
fn enum_field<T: Copy + PartialEq>(
    m: &Map<String, Value>,
    key: &str,
    table: &[(&'static str, T)],
    default: T,
    path: &str,
    w: &mut Diagnostics,
) -> T {
    let Some(v) = m.get(key) else { return default };
    match table.iter().find(|(name, _)| Some(*name) == v.as_str()) {
        Some((_, x)) => *x,
        None => {
            w.push(|lang| {
                lang.invalid_default(&format!("{path}.{key}"), v, enum_name(table, &default))
            });
            default
        }
    }
}

/// 枚举值在 JSON 里的名字。
fn enum_name<T: PartialEq>(table: &[(&'static str, T)], x: &T) -> &'static str {
    table
        .iter()
        .find(|(_, v)| v == x)
        .map(|(n, _)| *n)
        .expect("枚举都在名字表里")
}

/// 解析 `switcher` 段；缺失时用默认值。
fn parse_switcher(v: Option<&Value>, w: &mut Diagnostics) -> SwitcherConfig {
    let defaults = default_switcher();
    let Some(v) = v else { return defaults };
    let Some(m) = v.as_object() else {
        w.push(|lang| lang.not_object_default("switcher"));
        return defaults;
    };
    let position = enum_field(m, "position", POSITIONS, defaults.position, "switcher", w);
    let show_delay_ms = match m.get("show_delay_ms") {
        None => defaults.show_delay_ms,
        Some(d) => match d.as_u64().filter(|x| *x <= MAX_SHOW_DELAY_MS) {
            Some(x) => x as u32,
            None => {
                w.push(|lang| lang.bad_delay(d, MAX_SHOW_DELAY_MS));
                defaults.show_delay_ms
            }
        },
    };
    let sets = match m.get("sets") {
        None => defaults.sets,
        Some(Value::Array(items)) if items.is_empty() => {
            w.push(|lang| i18n::EMPTY_SETS.text(lang).into());
            defaults.sets
        }
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| parse_set(item, i, defaults.sets.get(i), w))
            .collect(),
        Some(_) => {
            w.push(|lang| lang.set_not_array("switcher.sets"));
            defaults.sets
        }
    };
    SwitcherConfig {
        position,
        show_delay_ms,
        sets,
    }
}

/// 解析第 `i` 套快捷键：缺失字段取该套默认值，坏字段取默认值并记警告。
/// 快捷键不合法或没有非 Shift 修饰键时整套改用默认值；没有对应默认套（第 4 套起）时丢弃。
fn parse_set(
    item: &Value,
    i: usize,
    default: Option<&SwitcherSet>,
    w: &mut Diagnostics,
) -> Option<SwitcherSet> {
    let base = default
        .cloned()
        .unwrap_or_else(|| default_switcher().sets[0].clone());
    let path = format!("switcher.sets[{i}]");
    let fallback = |reason: Localized<String>, w: &mut Diagnostics| {
        let action = if default.is_some() {
            i18n::SET_DEFAULT
        } else {
            i18n::IGNORED
        };
        w.push(|lang| lang.bad_set(&path, reason.get(lang), action.text(lang)));
        default.cloned()
    };
    let Some(m) = item.as_object() else {
        return fallback(
            Localized::render(|lang| i18n::NOT_OBJECT.text(lang).into()),
            w,
        );
    };
    let shortcut = match m.get("shortcut") {
        None => base.shortcut,
        Some(Value::String(text)) => match Shortcut::parse_localized(text) {
            Ok(s) if s.mods.ctrl || s.mods.alt || s.mods.cmd => s,
            Ok(_) => return fallback(Localized::render(|lang| lang.modifier_required(text)), w),
            Err(e) => return fallback(e, w),
        },
        Some(other) => {
            return fallback(Localized::render(|lang| lang.shortcut_not_string(other)), w);
        }
    };
    let show_hints = match m.get("show_hints") {
        None => base.show_hints,
        Some(b) => b.as_bool().unwrap_or_else(|| {
            w.push(|lang| lang.invalid_default(&format!("{path}.show_hints"), b, "true"));
            true
        }),
    };
    let group_by_app = match m.get("group_by_app") {
        None => base.group_by_app,
        Some(b) => b.as_bool().unwrap_or_else(|| {
            w.push(|lang| lang.invalid_default(&format!("{path}.group_by_app"), b, "false"));
            false
        }),
    };
    let browser_tabs = match m.get("browser_tabs") {
        None => base.browser_tabs,
        Some(b) => b.as_bool().unwrap_or_else(|| {
            w.push(|lang| lang.invalid_default(&format!("{path}.browser_tabs"), b, "true"));
            true
        }),
    };
    Some(SwitcherSet {
        shortcut,
        apps: enum_field(m, "apps", APP_SCOPES, base.apps, &path, w),
        screens: enum_field(m, "screens", SCREEN_SCOPES, base.screens, &path, w),
        desktops: enum_field(m, "desktops", DESKTOP_SCOPES, base.desktops, &path, w),
        minimized: enum_field(m, "minimized", PLACEMENTS, base.minimized, &path, w),
        hidden: enum_field(m, "hidden", PLACEMENTS, base.hidden, &path, w),
        fullscreen: enum_field(m, "fullscreen", PLACEMENTS, base.fullscreen, &path, w),
        windowless: enum_field(m, "windowless", PLACEMENTS, base.windowless, &path, w),
        order: enum_field(m, "order", ORDERS, base.order, &path, w),
        style: enum_field(m, "style", STYLES, base.style, &path, w),
        on_release: enum_field(m, "on_release", ON_RELEASE, base.on_release, &path, w),
        show_hints,
        group_by_app,
        browser_tabs,
    })
}

/// 解析 `exceptions` 段；缺失时用本平台的默认例外，缺少 `app` 的条目丢弃。
fn parse_exceptions(v: Option<&Value>, w: &mut Diagnostics) -> Vec<Exception> {
    let Some(v) = v else {
        return default_exceptions(cfg!(windows));
    };
    let Some(items) = v.as_array() else {
        w.push(|lang| lang.exceptions_not_array("exceptions"));
        return default_exceptions(cfg!(windows));
    };
    let mut out = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let path = format!("exceptions[{i}]");
        let Some(m) = item.as_object() else {
            w.push(|lang| lang.object_ignored(&path));
            continue;
        };
        let Some(app) = m
            .get("app")
            .and_then(Value::as_str)
            .filter(|a| !a.is_empty())
        else {
            w.push(|lang| lang.app_missing(&path));
            continue;
        };
        let hide = match m.get("hide") {
            None => false,
            Some(b) => b.as_bool().unwrap_or_else(|| {
                w.push(|lang| lang.invalid_default(&format!("{path}.hide"), b, "false"));
                false
            }),
        };
        out.push(Exception {
            app: app.to_owned(),
            hide,
            no_intercept: enum_field(
                m,
                "no_intercept",
                NO_INTERCEPT,
                NoIntercept::Never,
                &path,
                w,
            ),
        });
    }
    out
}

/// `switcher` 段的 JSON 形式（与 `parse_switcher` 对应）。
fn switcher_json(c: &SwitcherConfig) -> Value {
    let sets: Vec<Value> = c
        .sets
        .iter()
        .map(|s| {
            json!({
                "shortcut": s.shortcut.to_string(),
                "apps": enum_name(APP_SCOPES, &s.apps),
                "screens": enum_name(SCREEN_SCOPES, &s.screens),
                "desktops": enum_name(DESKTOP_SCOPES, &s.desktops),
                "minimized": enum_name(PLACEMENTS, &s.minimized),
                "hidden": enum_name(PLACEMENTS, &s.hidden),
                "fullscreen": enum_name(PLACEMENTS, &s.fullscreen),
                "windowless": enum_name(PLACEMENTS, &s.windowless),
                "order": enum_name(ORDERS, &s.order),
                "style": enum_name(STYLES, &s.style),
                "on_release": enum_name(ON_RELEASE, &s.on_release),
                "show_hints": s.show_hints,
                "group_by_app": s.group_by_app,
                "browser_tabs": s.browser_tabs,
            })
        })
        .collect();
    json!({
        "position": enum_name(POSITIONS, &c.position),
        "show_delay_ms": c.show_delay_ms,
        "sets": sets,
    })
}

/// 默认快捷键，其余动作不绑定。
/// - Windows：以 Ctrl+Alt 为主，共 22 项。
/// - macOS：⌃⇧⌘ 系，换屏为 ⌃⌥⌘←/→，共 18 项。
pub fn default_bindings(windows: bool) -> BTreeMap<Action, Option<Shortcut>> {
    use Action::*;
    let mac: [(Action, &str); 18] = [
        (AlmostMaximize, "ctrl+shift+cmd+m"),
        (BottomHalf, "ctrl+shift+cmd+down"),
        (BottomLeft, "ctrl+shift+cmd+j"),
        (BottomRight, "ctrl+shift+cmd+k"),
        (Center, "ctrl+shift+cmd+c"),
        (CenterTwoThirds, "ctrl+shift+cmd+p"),
        (Larger, "ctrl+shift+cmd+equal"),
        (LeftHalf, "ctrl+shift+cmd+left"),
        (Maximize, "ctrl+shift+cmd+f"),
        (MaximizeHeight, "ctrl+shift+cmd+h"),
        (NextDisplay, "ctrl+alt+cmd+right"),
        (PreviousDisplay, "ctrl+alt+cmd+left"),
        (Restore, "ctrl+shift+cmd+z"),
        (RightHalf, "ctrl+shift+cmd+right"),
        (Smaller, "ctrl+shift+cmd+minus"),
        (TopHalf, "ctrl+shift+cmd+up"),
        (TopLeft, "ctrl+shift+cmd+u"),
        (TopRight, "ctrl+shift+cmd+i"),
    ];
    let win: [(Action, &str); 22] = [
        (LeftHalf, "ctrl+alt+left"),
        (RightHalf, "ctrl+alt+right"),
        (TopHalf, "ctrl+alt+up"),
        (BottomHalf, "ctrl+alt+down"),
        (TopLeft, "ctrl+alt+u"),
        (TopRight, "ctrl+alt+i"),
        (BottomLeft, "ctrl+alt+j"),
        (BottomRight, "ctrl+alt+k"),
        (FirstThird, "ctrl+alt+d"),
        (CenterThird, "ctrl+alt+f"),
        (LastThird, "ctrl+alt+g"),
        (FirstTwoThirds, "ctrl+alt+e"),
        (LastTwoThirds, "ctrl+alt+t"),
        (Maximize, "ctrl+alt+enter"),
        (MaximizeHeight, "ctrl+alt+shift+up"),
        (Center, "ctrl+alt+c"),
        (Restore, "ctrl+alt+backspace"),
        (Larger, "ctrl+alt+equal"),
        (Smaller, "ctrl+alt+minus"),
        (PreviousDisplay, "ctrl+alt+cmd+left"),
        (NextDisplay, "ctrl+alt+cmd+right"),
        (CenterTwoThirds, "ctrl+alt+r"),
    ];
    let mut map: BTreeMap<Action, Option<Shortcut>> =
        Action::ALL.iter().map(|&a| (a, None)).collect();
    let table: &[(Action, &str)] = if windows { &win } else { &mac };
    for &(a, s) in table {
        map.insert(a, Some(s.parse().expect("默认快捷键合法")));
    }
    map
}

/// 配置的来源。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadSource {
    /// 文件不存在，使用默认配置。
    Missing,
    /// 文件已解析（可能有警告）。
    Parsed,
    /// 文件无法使用，整份配置用默认值；调用方不得覆盖原文件。
    Unreadable,
}

/// 读入结果。
#[derive(Clone, Debug)]
pub struct LoadReport {
    pub config: Config,
    pub warnings: Vec<String>,
    english_warnings: Vec<String>,
    pub source: LoadSource,
}

/// 在同一次字段校验中保留两种说明，日志和已有调用方继续使用中文。
#[derive(Default)]
struct Diagnostics {
    zh: Vec<String>,
    en: Vec<String>,
}

impl Diagnostics {
    /// 按两种语言记录同一项校验发现。
    fn push(&mut self, render: impl Fn(Lang) -> String) {
        self.zh.push(render(Lang::Zh));
        self.en.push(render(Lang::En));
    }
}

fn parse_function_keys(value: Option<&Value>, w: &mut Diagnostics) -> Vec<Rule> {
    let mut out = Vec::new();
    let Some(value) = value else {
        return out;
    };
    let Some(rows) = value.as_array() else {
        w.push(|lang| lang.invalid_as("function_keys", value, "[]"));
        return out;
    };
    let mut seen = HashSet::new();
    for (i, row) in rows.iter().enumerate() {
        let parse = || {
            let to = match row.get("to") {
                None => "",
                Some(v) => v.as_str()?,
            };
            Rule::new(row.get("app")?.as_str()?, row.get("from")?.as_str()?, to)
        };
        if let Some(rule) = parse()
            && seen.insert((rule.app.to_ascii_lowercase(), rule.from))
        {
            out.push(rule);
        } else {
            w.push(|lang| match lang {
                Lang::Zh => format!("function_keys[{i}] 无效或重复，已忽略"),
                Lang::En => format!("Ignored invalid or duplicate function_keys[{i}]"),
            });
        }
    }
    out
}

impl LoadReport {
    /// 返回指定语言的诊断，保持解析时的顺序和配置路径。
    pub fn warnings_in(&self, lang: Lang) -> &[String] {
        match lang {
            Lang::Zh => &self.warnings,
            Lang::En => &self.english_warnings,
        }
    }

    /// 无法读取整份配置时使用默认配置，并保留原始失败原因的两种说明。
    fn unreadable(render: impl Fn(Lang) -> String) -> Self {
        Self {
            config: Config::default(),
            warnings: vec![render(Lang::Zh)],
            english_warnings: vec![render(Lang::En)],
            source: LoadSource::Unreadable,
        }
    }
}

/// 解析配置文本。
pub fn parse(json: &str) -> LoadReport {
    let root = match serde_json::from_str::<Value>(json) {
        Ok(Value::Object(m)) => m,
        Ok(_) => return LoadReport::unreadable(|lang| i18n::BAD_ROOT.text(lang).into()),
        Err(e) => return LoadReport::unreadable(|lang| lang.bad_json(&e)),
    };
    let mut w = Diagnostics::default();
    match root.get("version") {
        None => {}
        Some(v) => match v.as_u64() {
            Some(1) => {}
            Some(n) if n > 1 => return LoadReport::unreadable(|lang| lang.unsupported_version(n)),
            _ => w.push(|lang| lang.invalid_as("version", v, "1")),
        },
    }
    let config = Config {
        version: CONFIG_VERSION,
        language: match root.get("language") {
            None => Language::System,
            Some(value) => match LANGUAGES
                .iter()
                .find(|(name, _)| Some(*name) == value.as_str())
            {
                Some((_, language)) => *language,
                None => {
                    w.push(|lang| lang.invalid_as("language", value, "system"));
                    Language::System
                }
            },
        },
        layout: parse_layout(root.get("layout"), &mut w),
        bindings: parse_bindings(root.get("bindings"), &mut w),
        function_keys: parse_function_keys(root.get("function_keys"), &mut w),
        custom_sizes: parse_custom_sizes(root.get("custom_sizes"), &mut w),
        display_shortcuts: parse_display_shortcuts(root.get("display_shortcuts"), &mut w),
        ignored_apps: parse_ignored(root.get("ignored_apps"), "ignored_apps", &mut w),
        switcher: parse_switcher(root.get("switcher"), &mut w),
        exceptions: parse_exceptions(root.get("exceptions"), &mut w),
        menu_icon: match root.get("menu_icon") {
            None => true,
            Some(Value::Bool(b)) => *b,
            Some(v) => {
                w.push(|lang| lang.invalid_as("menu_icon", v, "true"));
                true
            }
        },
        mouse_drag: parse_mouse_drag(root.get("mouse_drag"), &mut w),
        hover_focus: parse_hover_focus(root.get("hover_focus"), &mut w),
        update_check: match root.get("update_check") {
            None => true,
            Some(Value::Bool(b)) => *b,
            Some(v) => {
                w.push(|lang| lang.invalid_as("update_check", v, "true"));
                true
            }
        },
        hyper: parse_hyper(root.get("hyper"), cfg!(windows), &mut w),
    };
    LoadReport {
        config,
        warnings: w.zh,
        english_warnings: w.en,
        source: LoadSource::Parsed,
    }
}

/// 解析 `mouse_drag` 段：缺少时取平台默认值；某项无效时该项取默认值并记警告；
/// 两组修饰键合起来无效（为空或相同）时两组都取默认值并记警告。
fn parse_mouse_drag(v: Option<&Value>, w: &mut Diagnostics) -> DragSettings {
    let default = default_drag(cfg!(windows));
    let mut out = default;
    let Some(v) = v else { return out };
    let Some(m) = v.as_object() else {
        w.push(|lang| lang.not_object_default("mouse_drag"));
        return out;
    };
    if let Some(b) = m.get("enabled") {
        match b.as_bool() {
            Some(x) => out.enabled = x,
            None => w.push(|lang| lang.invalid_fallback("mouse_drag.enabled", b)),
        }
    }
    for (key, slot) in [
        ("move", &mut out.move_mods),
        ("resize", &mut out.resize_mods),
    ] {
        if let Some(t) = m.get(key) {
            match t.as_str().map(parse_mods) {
                Some(Ok(mods)) => *slot = mods,
                _ => w.push(|lang| lang.invalid_fallback(&format!("mouse_drag.{key}"), t)),
            }
        }
    }
    if let Err(e) = crate::drag::validate_drag_modifiers(&out) {
        w.push(|lang| lang.bad_drag(e.text(lang)));
        out.move_mods = default.move_mods;
        out.resize_mods = default.resize_mods;
    }
    out
}

/// 解析 `hover_focus` 段：缺少时取默认值；某项无效时该项取默认值并记警告。
fn parse_hover_focus(v: Option<&Value>, w: &mut Diagnostics) -> HoverFocusSettings {
    let mut out = HoverFocusSettings::default();
    let Some(v) = v else { return out };
    let Some(m) = v.as_object() else {
        w.push(|lang| lang.not_object_default("hover_focus"));
        return out;
    };
    for (key, slot) in [
        ("enabled", &mut out.enabled),
        ("require_stop", &mut out.require_stop),
        (
            "require_multiple_displays",
            &mut out.require_multiple_displays,
        ),
        ("require_display_change", &mut out.require_display_change),
        ("ignore_space_change", &mut out.ignore_space_change),
    ] {
        if let Some(b) = m.get(key) {
            match b.as_bool() {
                Some(x) => *slot = x,
                None => w.push(|lang| lang.invalid_fallback(&format!("hover_focus.{key}"), b)),
            }
        }
    }
    if let Some(d) = m.get("delay_ms") {
        match d
            .as_u64()
            .and_then(|n| DELAYS_MS.iter().find(|&&x| u64::from(x) == n))
        {
            Some(&ms) => out.delay_ms = ms,
            None => w.push(|lang| lang.invalid_fallback("hover_focus.delay_ms", d)),
        }
    }
    if let Some(k) = m.get("pause_key") {
        match k.as_str().and_then(PauseKey::parse) {
            Some(key) => out.pause_key = key,
            None => w.push(|lang| lang.invalid_fallback("hover_focus.pause_key", k)),
        }
    }
    out.ignored_apps = parse_ignored(m.get("ignored_apps"), "hover_focus.ignored_apps", w);
    out
}

/// 解析 `hyper` 段：不是对象时整段取默认；键、点按动作不合法（含本平台不提供的键）时该项取默认；
/// 转换记录中读不了的条目丢弃。每处问题记一条警告。`windows` 为当前平台是否 Windows。
fn parse_hyper(v: Option<&Value>, windows: bool, w: &mut Diagnostics) -> HyperSettings {
    let mut out = HyperSettings::default();
    let Some(v) = v else { return out };
    let Some(m) = v.as_object() else {
        w.push(|lang| lang.not_object_default("hyper"));
        return out;
    };
    match m.get("key") {
        None | Some(Value::Null) => {}
        Some(k) => match k
            .as_str()
            .and_then(HyperKey::parse)
            .filter(|key| HyperKey::choices(windows).contains(key))
        {
            Some(key) => out.key = Some(key),
            None => w.push(|lang| lang.invalid_fallback("hyper.key", k)),
        },
    }
    if let Some(t) = m.get("tap") {
        match t.as_str().and_then(TapAction::parse) {
            Some(tap) => out.tap = tap,
            None => w.push(|lang| lang.invalid_fallback("hyper.tap", t)),
        }
    }
    if let Some(r) = m.get("relay") {
        match r.as_str().and_then(HyperRelay::parse) {
            Some(relay) => out.relay = relay,
            None => w.push(|lang| lang.invalid_fallback("hyper.relay", r)),
        }
    }
    match m.get("converted") {
        None => {}
        Some(Value::Array(items)) => {
            for (i, item) in items.iter().enumerate() {
                match parse_converted(item) {
                    Some(c) => out.converted.push(c),
                    None => w.push(|lang| lang.bad_hyper_converted(i + 1)),
                }
            }
        }
        Some(c) => w.push(|lang| lang.invalid_fallback("hyper.converted", c)),
    }
    out
}

/// 一条转换记录：`target` 为绑定目标的 serde 形式，`before` / `after` 为快捷键字符串；任一项读不了返回 None。
fn parse_converted(v: &Value) -> Option<Converted> {
    let shortcut = |key: &str| v.get(key)?.as_str()?.parse::<Shortcut>().ok();
    Some(Converted {
        target: serde_json::from_value(v.get("target")?.clone()).ok()?,
        before: shortcut("before")?,
        after: shortcut("after")?,
    })
}

/// 解析 `layout` 段；不合法的字段取默认值并记警告。
fn parse_layout(v: Option<&Value>, w: &mut Diagnostics) -> LayoutSettings {
    let mut out = Config::default().layout;
    let Some(v) = v else { return out };
    let Some(m) = v.as_object() else {
        w.push(|lang| lang.not_object_default("layout"));
        return out;
    };
    if let Some(g) = m.get("gap") {
        match g.as_f64().filter(|x| *x >= 0.0) {
            Some(x) => out.gap = x,
            None => w.push(|lang| lang.invalid_default("layout.gap", g, "0")),
        }
    }
    if let Some(b) = m.get("gap_outer") {
        match b.as_bool() {
            Some(x) => out.gap_outer = x,
            None => w.push(|lang| lang.invalid_default("layout.gap_outer", b, "true")),
        }
    }
    if let Some(r) = m.get("repeat_mode") {
        match serde_json::from_value::<RepeatMode>(r.clone()) {
            Ok(x) => out.repeat_mode = x,
            Err(_) => w.push(|lang| lang.invalid_default("layout.repeat_mode", r, "cycle_size")),
        }
    }
    out
}

/// 解析 `bindings` 段：缺少的动作用默认绑定，`null` 表示不绑定。
fn parse_bindings(v: Option<&Value>, w: &mut Diagnostics) -> BTreeMap<Action, Option<Shortcut>> {
    let defaults = default_bindings(cfg!(windows));
    let mut out = defaults.clone();
    let Some(v) = v else { return out };
    let Some(m) = v.as_object() else {
        w.push(|lang| lang.bad_bindings("bindings"));
        return out;
    };
    for (name, value) in m {
        let Ok(action) = serde_json::from_value::<Action>(Value::String(name.clone())) else {
            w.push(|lang| lang.unknown_action(name));
            continue;
        };
        let parsed = match value {
            Value::Null => Ok(None),
            Value::String(s) => Shortcut::parse_localized(s).map(Some),
            other => Err(Localized::render(|lang| lang.not_string(other))),
        };
        match parsed {
            Ok(sc) => {
                out.insert(action, sc);
            }
            Err(e) => w.push(|lang| lang.bad_binding(name, e.get(lang))),
        }
    }
    out
}

/// 解析 `display_shortcuts` 段：缺段为空列表；格式错误的元素记警告并视为未绑定（保留位置，序号不错位）。
fn parse_display_shortcuts(v: Option<&Value>, w: &mut Diagnostics) -> Vec<Option<Shortcut>> {
    let Some(v) = v else { return Vec::new() };
    let Some(items) = v.as_array() else {
        w.push(|lang| lang.not_array_ignored("display_shortcuts"));
        return Vec::new();
    };
    let mut out: Vec<Option<Shortcut>> = items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let parsed = match item {
                Value::Null => Ok(None),
                Value::String(s) => Shortcut::parse_localized(s).map(Some),
                other => Err(Localized::render(|lang| lang.not_string(other))),
            };
            parsed.unwrap_or_else(|e| {
                w.push(|lang| lang.bad_display_shortcut(i + 1, e.get(lang)));
                None
            })
        })
        .collect();
    while out.last() == Some(&None) {
        out.pop();
    }
    out
}

/// 解析 `custom_sizes` 段；不合法的条目丢弃并记警告。
fn parse_custom_sizes(v: Option<&Value>, w: &mut Diagnostics) -> Vec<CustomSize> {
    let Some(v) = v else { return Vec::new() };
    let Some(items) = v.as_array() else {
        w.push(|lang| lang.not_array_ignored("custom_sizes"));
        return Vec::new();
    };
    let mut out = Vec::new();
    for (i, item) in items.iter().enumerate() {
        match parse_custom_size(item, i, w) {
            Ok(c) => out.push(c),
            Err(e) => w.push(|lang| lang.bad_custom(i + 1, e.get(lang))),
        }
    }
    out
}

/// 解析一条自定义尺寸；返回 `Err(原因)` 表示整条丢弃。快捷键无法解析时保留该条但不绑定。
fn parse_custom_size(
    item: &Value,
    index: usize,
    w: &mut Diagnostics,
) -> Result<CustomSize, Localized<String>> {
    let m = item
        .as_object()
        .ok_or_else(|| Localized::render(|lang| i18n::NOT_OBJECT.text(lang).into()))?;
    let name = m
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("自定义 {}", index + 1));
    let shortcut = match m.get("shortcut") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => match Shortcut::parse_localized(s) {
            Ok(sc) => Some(sc),
            Err(e) => {
                w.push(|lang| lang.custom_key(index + 1, e.get(lang)));
                None
            }
        },
        Some(other) => {
            w.push(|lang| lang.custom_key_type(index + 1, other));
            None
        }
    };
    let dim = |key: &str| -> Result<Option<f64>, Localized<String>> {
        match m.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_f64()
                .filter(|x| *x > 0.0)
                .map(Some)
                .ok_or_else(|| Localized::render(|lang| lang.bad_dim(key, v))),
        }
    };
    let position = match m.get("position") {
        None => Position::Center,
        Some(v) => parse_position(v)
            .ok_or_else(|| Localized::render(|lang| lang.bad_field("position", v)))?,
    };
    let display = match m.get("display") {
        None => TargetDisplay::Same,
        Some(v) => parse_display(v)
            .ok_or_else(|| Localized::render(|lang| lang.bad_field("display", v)))?,
    };
    Ok(CustomSize {
        name,
        shortcut,
        position,
        width: dim("width")?,
        height: dim("height")?,
        display,
    })
}

/// 解析位置：字符串取值，或 `{"origin":{"x":数,"y":数}}`。
fn parse_position(v: &Value) -> Option<Position> {
    if let Some(o) = v.get("origin") {
        return Some(Position::Origin {
            x: o.get("x")?.as_f64()?,
            y: o.get("y")?.as_f64()?,
        });
    }
    Some(match v.as_str()? {
        "center" => Position::Center,
        "top" => Position::Top,
        "bottom" => Position::Bottom,
        "left" => Position::Left,
        "right" => Position::Right,
        "top_left" => Position::TopLeft,
        "top_right" => Position::TopRight,
        "bottom_left" => Position::BottomLeft,
        "bottom_right" => Position::BottomRight,
        _ => return None,
    })
}

/// 解析目标显示器：`same`、`next`、`previous`，或 `{"index":非负整数}`。
fn parse_display(v: &Value) -> Option<TargetDisplay> {
    if let Some(i) = v.get("index") {
        return Some(TargetDisplay::Index(usize::try_from(i.as_u64()?).ok()?));
    }
    Some(match v.as_str()? {
        "same" => TargetDisplay::Same,
        "next" => TargetDisplay::Next,
        "previous" => TargetDisplay::Previous,
        _ => return None,
    })
}

/// 解析位于 `path` 的应用名单（如 `ignored_apps`）：不是数组时整个忽略，丢弃非字符串元素。
fn parse_ignored(v: Option<&Value>, path: &str, w: &mut Diagnostics) -> Vec<String> {
    let Some(v) = v else { return Vec::new() };
    let Some(items) = v.as_array() else {
        w.push(|lang| lang.not_array_ignored(path));
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        match item.as_str() {
            Some(s) => out.push(s.to_owned()),
            None => w.push(|lang| lang.ignored_app_type(path, item)),
        }
    }
    out
}

/// 转换为 JSON：全部 40 个动作都写出（不绑定为 `null`），自定义尺寸中为 `None` 的字段省略。
pub fn to_value(cfg: &Config) -> Value {
    let bindings: Map<String, Value> = cfg
        .bindings
        .iter()
        .map(|(a, s)| {
            let name = serde_json::to_value(a)
                .expect("动作可序列化")
                .as_str()
                .expect("动作序列化为字符串")
                .to_owned();
            (
                name,
                s.map_or(Value::Null, |s| Value::String(s.to_string())),
            )
        })
        .collect();
    let customs: Vec<Value> = cfg
        .custom_sizes
        .iter()
        .map(|c| {
            let mut m = Map::new();
            m.insert("name".into(), json!(c.name));
            if let Some(s) = c.shortcut {
                m.insert("shortcut".into(), json!(s.to_string()));
            }
            m.insert("position".into(), position_json(c.position));
            if let Some(v) = c.width {
                m.insert("width".into(), json!(v));
            }
            if let Some(v) = c.height {
                m.insert("height".into(), json!(v));
            }
            m.insert("display".into(), display_json(c.display));
            Value::Object(m)
        })
        .collect();
    json!({
        "version": cfg.version,
        "language": enum_name(LANGUAGES, &cfg.language),
        "layout": serde_json::to_value(&cfg.layout).expect("布局设置可序列化"),
        "bindings": bindings,
        "function_keys": cfg.function_keys.iter().map(|r| json!({
            "app": r.app, "from": r.from.to_string(), "to": r.to.to_string()
        })).collect::<Vec<_>>(),
        "custom_sizes": customs,
        "display_shortcuts": cfg
            .display_shortcuts
            .iter()
            .map(|s| s.map_or(Value::Null, |s| Value::String(s.to_string())))
            .collect::<Vec<_>>(),
        "ignored_apps": cfg.ignored_apps,
        "switcher": switcher_json(&cfg.switcher),
        "exceptions": cfg.exceptions.iter().map(|e| json!({
            "app": e.app,
            "hide": e.hide,
            "no_intercept": enum_name(NO_INTERCEPT, &e.no_intercept),
        })).collect::<Vec<_>>(),
        "menu_icon": cfg.menu_icon,
        "mouse_drag": {
            "enabled": cfg.mouse_drag.enabled,
            "move": mods_text(cfg.mouse_drag.move_mods),
            "resize": mods_text(cfg.mouse_drag.resize_mods),
        },
        "hover_focus": {
            "enabled": cfg.hover_focus.enabled,
            "require_stop": cfg.hover_focus.require_stop,
            "delay_ms": cfg.hover_focus.delay_ms,
            "require_multiple_displays": cfg.hover_focus.require_multiple_displays,
            "require_display_change": cfg.hover_focus.require_display_change,
            "ignore_space_change": cfg.hover_focus.ignore_space_change,
            "pause_key": cfg.hover_focus.pause_key.name(),
            "ignored_apps": cfg.hover_focus.ignored_apps,
        },
        "update_check": cfg.update_check,
        "hyper": {
            "key": cfg.hyper.key.map(HyperKey::name),
            "tap": cfg.hyper.tap.name(),
            "relay": cfg.hyper.relay.name(),
            "converted": cfg.hyper.converted.iter().map(|c| json!({
                "target": c.target,
                "before": c.before.to_string(),
                "after": c.after.to_string(),
            })).collect::<Vec<_>>(),
        },
    })
}

/// 配置文件的完整文本（缩进 JSON 加末尾换行），与 `save_atomic` 写出的内容逐字节相同。
pub fn to_json_string(cfg: &Config) -> String {
    let mut text = serde_json::to_string_pretty(&to_value(cfg)).expect("配置可序列化");
    text.push('\n');
    text
}

/// 位置的 JSON 形式（与 `parse_position` 对应）。
fn position_json(p: Position) -> Value {
    let s = match p {
        Position::Center => "center",
        Position::Top => "top",
        Position::Bottom => "bottom",
        Position::Left => "left",
        Position::Right => "right",
        Position::TopLeft => "top_left",
        Position::TopRight => "top_right",
        Position::BottomLeft => "bottom_left",
        Position::BottomRight => "bottom_right",
        Position::Origin { x, y } => return json!({ "origin": { "x": x, "y": y } }),
    };
    json!(s)
}

/// 目标显示器的 JSON 形式（与 `parse_display` 对应）。
fn display_json(d: TargetDisplay) -> Value {
    match d {
        TargetDisplay::Same => json!("same"),
        TargetDisplay::Next => json!("next"),
        TargetDisplay::Previous => json!("previous"),
        TargetDisplay::Index(i) => json!({ "index": i }),
    }
}

/// 读取配置文件。文件不存在时返回默认配置（`Missing`）；本函数从不写文件。
pub fn load(path: &Path) -> LoadReport {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => LoadReport {
            config: Config::default(),
            warnings: Vec::new(),
            english_warnings: Vec::new(),
            source: LoadSource::Missing,
        },
        Err(e) => LoadReport::unreadable(|lang| lang.read_failed(path.display(), &e)),
    }
}

/// 原子写入配置：先写同目录的 `<文件名>.tmp`，再重命名为目标文件；目录不存在时创建。
pub fn save_atomic(path: &Path, cfg: &Config) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(to_json_string(cfg).as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binding::BindingTarget;
    use crate::hover_focus::{HoverFocusSettings, PauseKey};
    use crate::hyper::{Converted, HyperKey, HyperRelay, HyperSettings, TapAction};

    /// 缺少 `hover_focus` 段时取默认值：功能关闭、停下才切换、等 50 毫秒、按 Ctrl 暂停。
    #[test]
    fn hover_focus_defaults_when_missing() {
        let h = parse("{}").config.hover_focus;
        assert_eq!(h, HoverFocusSettings::default());
        assert!(!h.enabled && h.require_stop && h.delay_ms == 50);
        assert!(
            !h.require_multiple_displays && !h.require_display_change && !h.ignore_space_change
        );
        assert_eq!(h.pause_key, PauseKey::Ctrl);
        assert!(h.ignored_apps.is_empty());
    }

    /// 各项都能读入，写回的 JSON 与读入的相同；`none` 表示不使用暂停键。
    #[test]
    fn hover_focus_parse_and_write() {
        let text = r#"{"hover_focus":{"enabled":true,"require_stop":false,"delay_ms":200,
            "require_multiple_displays":true,"require_display_change":true,"ignore_space_change":true,
            "pause_key":"alt","ignored_apps":["com.a","b.exe"]}}"#;
        let r = parse(text);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let h = &r.config.hover_focus;
        assert!(h.enabled && !h.require_stop && h.delay_ms == 200);
        assert_eq!(h.pause_key, PauseKey::Alt);
        assert_eq!(
            to_value(&r.config)["hover_focus"],
            serde_json::from_str::<Value>(text).unwrap()["hover_focus"]
        );
        assert_eq!(
            parse(r#"{"hover_focus":{"pause_key":"none"}}"#)
                .config
                .hover_focus
                .pause_key,
            PauseKey::Off
        );
    }

    /// 无效的项各记一条警告并取默认值；整段不是对象时全部取默认值。
    #[test]
    fn hover_focus_invalid_falls_back() {
        let r = parse(
            r#"{"hover_focus":{"enabled":"yes","delay_ms":75,"pause_key":"shift","ignored_apps":[1,"a.exe"]}}"#,
        );
        let h = &r.config.hover_focus;
        assert!(!h.enabled && h.delay_ms == 50 && h.pause_key == PauseKey::Ctrl);
        assert_eq!(h.ignored_apps, vec!["a.exe".to_owned()]);
        for key in [
            "hover_focus.enabled",
            "hover_focus.delay_ms",
            "hover_focus.pause_key",
            "hover_focus.ignored_apps",
        ] {
            assert!(
                r.warnings.iter().any(|w| w.contains(key)),
                "{key}: {:?}",
                r.warnings
            );
        }
        let r = parse(r#"{"hover_focus":3}"#);
        assert_eq!(r.config.hover_focus, HoverFocusSettings::default());
        assert!(r.warnings.iter().any(|w| w.contains("hover_focus")));
    }

    #[test]
    fn mouse_drag_parse_and_write() {
        let r =
            parse(r#"{"mouse_drag":{"enabled":false,"move":"ctrl+alt+cmd","resize":"alt+cmd"}}"#);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(!r.config.mouse_drag.enabled);
        assert_eq!(
            to_value(&r.config)["mouse_drag"],
            json!({"enabled": false, "move": "ctrl+alt+cmd", "resize": "alt+cmd"})
        );
        let missing = parse("{}");
        assert!(missing.warnings.is_empty(), "{:?}", missing.warnings);
        assert_eq!(
            missing.config.mouse_drag,
            crate::drag::default_drag(cfg!(windows))
        );
    }

    #[test]
    fn mouse_drag_invalid_falls_back() {
        let bad_key = parse(r#"{"mouse_drag":{"move":"ctrl+a"}}"#);
        assert!(
            bad_key
                .warnings
                .iter()
                .any(|w| w.contains("mouse_drag.move")),
            "{:?}",
            bad_key.warnings
        );
        assert_eq!(
            bad_key.config.mouse_drag,
            crate::drag::default_drag(cfg!(windows))
        );
        let same = parse(r#"{"mouse_drag":{"move":"alt+cmd","resize":"cmd+alt"}}"#);
        assert!(
            same.warnings.iter().any(|w| w.contains("mouse_drag")),
            "{:?}",
            same.warnings
        );
        assert_eq!(
            same.config.mouse_drag,
            crate::drag::default_drag(cfg!(windows))
        );
    }
    use crate::action::Action;
    use crate::custom::{Position, TargetDisplay};
    use std::path::PathBuf;

    fn tmp_dir(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("tabtile-core-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const SAMPLE: &str = r#"{ "version": 1,
      "layout": { "gap": 0, "gap_outer": true, "repeat_mode": "cycle_size" },
      "bindings": { "left_half": "ctrl+alt+left", "almost_maximize": null },
      "custom_sizes": [ { "name": "居中 800×600", "shortcut": "ctrl+alt+shift+c", "position": "center",
                          "width": 800, "height": 600, "display": "same" } ],
      "ignored_apps": ["com.example.app", "notepad.exe"] }"#;

    #[test]
    fn switcher_defaults_match_spec() {
        // 默认三套，两个平台相同（⌘ 在 Windows 上即 Win 键），样式都用应用图标。
        use crate::switcher::*;
        let c = default_switcher();
        assert_eq!(
            (c.position, c.show_delay_ms),
            (OverlayPosition::MouseScreen, 0)
        );
        let got: Vec<_> = c
            .sets
            .iter()
            .map(|s| (s.shortcut.to_string(), s.apps, s.screens, s.windowless))
            .collect();
        assert_eq!(
            got,
            vec![
                (
                    "cmd+tab".to_owned(),
                    AppScope::All,
                    ScreenScope::All,
                    Placement::End
                ),
                (
                    "alt+tab".to_owned(),
                    AppScope::All,
                    ScreenScope::SwitcherScreen,
                    Placement::Hide
                ),
                (
                    "cmd+grave".to_owned(),
                    AppScope::Current,
                    ScreenScope::All,
                    Placement::End
                ),
            ]
        );
        for s in &c.sets {
            assert_eq!(s.desktops, DesktopScope::All);
            assert_eq!(
                (s.minimized, s.hidden, s.fullscreen),
                (Placement::Show, Placement::Show, Placement::Show)
            );
            assert_eq!(
                (s.order, s.style, s.on_release, s.show_hints),
                (Order::Recent, Style::Icons, OnRelease::Switch, true)
            );
        }
    }

    #[test]
    fn missing_sections_use_defaults_without_warning() {
        let r = parse(r#"{"version":1}"#);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(r.config.switcher, default_switcher());
        assert_eq!(r.config.exceptions, default_exceptions(cfg!(windows)));
    }

    #[test]
    fn switcher_roundtrip() {
        use crate::switcher::*;
        let mut cfg = Config::default();
        cfg.switcher.position = OverlayPosition::FocusedWindowScreen;
        cfg.switcher.show_delay_ms = 300;
        let s = &mut cfg.switcher.sets[1];
        s.shortcut = "ctrl+shift+grave".parse().unwrap();
        s.screens = ScreenScope::SwitcherScreen;
        s.desktops = DesktopScope::Current;
        s.minimized = Placement::End;
        s.hidden = Placement::Hide;
        s.fullscreen = Placement::End;
        s.order = Order::Name;
        s.style = Style::Thumbnails;
        s.on_release = OnRelease::KeepOpen;
        s.show_hints = false;
        s.group_by_app = true;
        cfg.exceptions = vec![Exception {
            app: "com.example.vm".into(),
            hide: true,
            no_intercept: NoIntercept::Frontmost,
        }];
        let d = tmp_dir("switcher");
        let p = d.join("config.json");
        save_atomic(&p, &cfg).unwrap();
        let r = load(&p);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(r.config, cfg);
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("\"on_release\": \"keep_open\""), "{text}");
    }

    #[test]
    fn browser_tabs_defaults_on_and_roundtrips() {
        assert!(default_switcher().sets.iter().all(|s| s.browser_tabs));
        let r = parse(r#"{"version":1,"switcher":{"sets":[{"shortcut":"cmd+grave"}]}}"#);
        assert!(r.config.switcher.sets[0].browser_tabs);
        let r = parse(
            r#"{"version":1,"switcher":{"sets":[{"shortcut":"cmd+grave","browser_tabs":false}]}}"#,
        );
        assert!(!r.config.switcher.sets[0].browser_tabs);
        let r = parse(
            r#"{"version":1,"switcher":{"sets":[{"shortcut":"cmd+grave","browser_tabs":3}]}}"#,
        );
        assert!(r.config.switcher.sets[0].browser_tabs);
        assert!(r.warnings.iter().any(|w| w.contains("browser_tabs")));
        // 关闭的值写回再读回仍为 false。
        let mut cfg = Config::default();
        cfg.switcher.sets[2].browser_tabs = false;
        let p = tmp_dir("browser-tabs").join("config.json");
        save_atomic(&p, &cfg).unwrap();
        let r = load(&p);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(!r.config.switcher.sets[2].browser_tabs);
        assert!(r.config.switcher.sets[0].browser_tabs);
    }

    #[test]
    fn group_by_app_defaults_off_and_roundtrips() {
        assert!(default_switcher().sets.iter().all(|s| !s.group_by_app));
        let r = parse(
            r#"{"version":1,"switcher":{"sets":[{"shortcut":"cmd+tab","group_by_app":true}]}}"#,
        );
        assert!(r.config.switcher.sets[0].group_by_app);
        let r =
            parse(r#"{"version":1,"switcher":{"sets":[{"shortcut":"cmd+tab","group_by_app":3}]}}"#);
        assert!(!r.config.switcher.sets[0].group_by_app);
        assert!(r.warnings.iter().any(|w| w.contains("group_by_app")));
    }

    #[test]
    fn bad_switcher_fields_fall_back() {
        use crate::switcher::*;
        let one = |json: &str| {
            let r = parse(json);
            assert_eq!(r.warnings.len(), 1, "{json}: {:?}", r.warnings);
            r.config
        };
        let c = one(r#"{"switcher":{"sets":[{"shortcut":"alt+tab","order":"foo"}]}}"#);
        assert_eq!(c.switcher.sets.len(), 1);
        assert_eq!(c.switcher.sets[0].order, Order::Recent);
        let c = one(r#"{"switcher":{"sets":[]}}"#);
        assert_eq!(c.switcher.sets, default_switcher().sets);
        let c = one(r#"{"switcher":{"show_delay_ms":5000}}"#);
        assert_eq!(c.switcher.show_delay_ms, 0);
        let c = one(r#"{"exceptions":[{"app":"x.exe","no_intercept":"x"}]}"#);
        assert_eq!(c.exceptions[0].no_intercept, NoIntercept::Never);
        // 没有非 Shift 修饰键：这一套改用该套的默认值。
        let c = one(r#"{"switcher":{"sets":[{"shortcut":"shift+tab","apps":"current"}]}}"#);
        assert_eq!(c.switcher.sets[0], default_switcher().sets[0]);
        // 字段缺失时取同位置那一套的默认值，不记警告。
        let r = parse(
            r#"{"switcher":{"sets":[{"shortcut":"cmd+tab"},{"shortcut":"alt+tab"},{"shortcut":"ctrl+grave"}]}}"#,
        );
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let sets = &r.config.switcher.sets;
        assert_eq!(
            (sets[1].apps, sets[1].screens, sets[1].windowless),
            (AppScope::All, ScreenScope::SwitcherScreen, Placement::Hide)
        );
        assert_eq!(sets[2].apps, AppScope::Current);
    }

    #[test]
    fn default_exceptions_per_platform() {
        use crate::switcher::NoIntercept;
        let mac: Vec<_> = default_exceptions(false)
            .into_iter()
            .map(|e| e.app)
            .collect();
        assert_eq!(
            mac,
            [
                "com.parallels.desktop.console",
                "com.parallels.macvm",
                "com.vmware.fusion",
                "com.utmapp.UTM",
                "org.virtualbox.app.VirtualBoxVM",
                "com.microsoft.rdc.macos",
                "com.apple.ScreenSharing",
            ]
        );
        let win: Vec<_> = default_exceptions(true)
            .into_iter()
            .map(|e| e.app)
            .collect();
        assert_eq!(
            win,
            [
                "vmware.exe",
                "vmconnect.exe",
                "virtualboxvm.exe",
                "mstsc.exe",
                "msrdc.exe"
            ]
        );
        assert!(
            default_exceptions(true)
                .iter()
                .chain(&default_exceptions(false))
                .all(|e| !e.hide && e.no_intercept == NoIntercept::Fullscreen)
        );
    }

    #[test]
    fn windows_defaults_unchanged() {
        let b = default_bindings(true);
        assert_eq!(b.len(), 40);
        assert_eq!(b.values().filter(|v| v.is_some()).count(), 22);
        let s = |a: Action| b[&a].map(|x| x.to_string());
        assert_eq!(s(Action::LeftHalf).as_deref(), Some("ctrl+alt+left"));
        assert_eq!(
            s(Action::NextDisplay).as_deref(),
            Some("ctrl+alt+cmd+right")
        );
        assert_eq!(s(Action::CenterTwoThirds).as_deref(), Some("ctrl+alt+r"));
        assert_eq!(s(Action::AlmostMaximize), None);
    }

    #[test]
    fn mac_defaults_match_expected_table() {
        // macOS 默认快捷键：⌃⇧⌘ 系，换屏为 ⌃⌥⌘←/→；其余动作不绑。
        let b = default_bindings(false);
        assert_eq!(b.len(), 40);
        let got: BTreeMap<Action, String> = b
            .iter()
            .filter_map(|(a, v)| v.map(|x| (*a, x.to_string())))
            .collect();
        let want: BTreeMap<Action, String> = [
            (Action::AlmostMaximize, "ctrl+shift+cmd+m"),
            (Action::BottomHalf, "ctrl+shift+cmd+down"),
            (Action::BottomLeft, "ctrl+shift+cmd+j"),
            (Action::BottomRight, "ctrl+shift+cmd+k"),
            (Action::Center, "ctrl+shift+cmd+c"),
            (Action::CenterTwoThirds, "ctrl+shift+cmd+p"),
            (Action::Larger, "ctrl+shift+cmd+equal"),
            (Action::LeftHalf, "ctrl+shift+cmd+left"),
            (Action::Maximize, "ctrl+shift+cmd+f"),
            (Action::MaximizeHeight, "ctrl+shift+cmd+h"),
            (Action::NextDisplay, "ctrl+alt+cmd+right"),
            (Action::PreviousDisplay, "ctrl+alt+cmd+left"),
            (Action::Restore, "ctrl+shift+cmd+z"),
            (Action::RightHalf, "ctrl+shift+cmd+right"),
            (Action::Smaller, "ctrl+shift+cmd+minus"),
            (Action::TopHalf, "ctrl+shift+cmd+up"),
            (Action::TopLeft, "ctrl+shift+cmd+u"),
            (Action::TopRight, "ctrl+shift+cmd+i"),
        ]
        .into_iter()
        .map(|(a, s)| (a, s.to_owned()))
        .collect();
        assert_eq!(got, want);
    }

    #[test]
    fn default_roundtrip() {
        let d = tmp_dir("roundtrip");
        let p = d.join("config.json");
        save_atomic(&p, &Config::default()).unwrap();
        let r = load(&p);
        assert_eq!(r.config, Config::default());
        assert!(matches!(r.source, LoadSource::Parsed));
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(!d.join("config.json.tmp").exists());
    }

    #[test]
    fn missing_file() {
        let d = tmp_dir("missing");
        let p = d.join("config.json");
        let r = load(&p);
        assert!(matches!(r.source, LoadSource::Missing));
        assert_eq!(r.config, Config::default());
        assert!(!p.exists());
    }

    #[test]
    fn invalid_json_is_unreadable_and_untouched() {
        let d = tmp_dir("invalid");
        let p = d.join("config.json");
        std::fs::write(&p, "{oops").unwrap();
        let r = load(&p);
        assert!(matches!(r.source, LoadSource::Unreadable));
        assert_eq!(r.config, Config::default());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{oops");
    }

    #[test]
    fn bad_entries_fall_back() {
        let r = parse(
            r#"{"version":1,"bindings":{"foo_bar":"ctrl+a","left_half":"ctrl+zzz","center":null}}"#,
        );
        assert!(matches!(r.source, LoadSource::Parsed));
        assert_eq!(r.warnings.len(), 2, "{:?}", r.warnings);
        assert_eq!(
            r.config.bindings[&Action::LeftHalf],
            default_bindings(cfg!(windows))[&Action::LeftHalf]
        );
        assert_eq!(r.config.bindings[&Action::Center], None);
        assert_eq!(
            r.config.bindings[&Action::RightHalf],
            default_bindings(cfg!(windows))[&Action::RightHalf]
        );
    }

    #[test]
    fn future_version_unreadable() {
        let r = parse(r#"{"version":2}"#);
        assert!(matches!(r.source, LoadSource::Unreadable));
        assert_eq!(r.config, Config::default());
    }

    #[test]
    fn custom_size_serde() {
        let r = parse(SAMPLE);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let c = &r.config.custom_sizes[0];
        assert_eq!(c.name, "居中 800×600");
        assert_eq!(c.position, Position::Center);
        assert_eq!(c.width, Some(800.0));
        assert_eq!(c.display, TargetDisplay::Same);
        assert_eq!(
            c.shortcut.map(|s| s.to_string()).as_deref(),
            Some("ctrl+alt+shift+c")
        );
        assert_eq!(
            r.config.ignored_apps,
            vec!["com.example.app", "notepad.exe"]
        );
        assert_eq!(r.config.bindings[&Action::AlmostMaximize], None);
        let o = parse(
            r#"{"custom_sizes":[{"position":{"origin":{"x":100,"y":50}},"display":{"index":1}}]}"#,
        );
        assert_eq!(
            o.config.custom_sizes[0].position,
            Position::Origin { x: 100.0, y: 50.0 }
        );
        assert_eq!(o.config.custom_sizes[0].display, TargetDisplay::Index(1));
        assert_eq!(o.config.custom_sizes[0].name, "自定义 1");
    }

    /// 显示器快捷键读入后写回：保留中间的未绑定项，去掉末尾连续的未绑定项。
    #[test]
    fn display_shortcuts_round_trip_trims_trailing_null() {
        let r = parse(r#"{"display_shortcuts":["ctrl+alt+cmd+1",null,"ctrl+alt+cmd+3",null]}"#);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(
            to_value(&r.config)["display_shortcuts"],
            json!(["ctrl+alt+cmd+1", null, "ctrl+alt+cmd+3"])
        );
    }

    /// 旧配置没有这一段：不告警，等同空列表。
    #[test]
    fn missing_display_shortcuts_no_warning() {
        let r = parse("{}");
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(r.config.display_shortcuts.is_empty());
        assert_eq!(to_value(&r.config)["display_shortcuts"], json!([]));
    }

    /// 格式错误的元素告警一次并当作未绑定：在中间时保留位置（后面的序号不错位），在末尾时随末尾的未绑定项去掉。
    #[test]
    fn invalid_display_shortcut_warns() {
        let r = parse(r#"{"display_shortcuts":["bogus","ctrl+alt+cmd+2"]}"#);
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert_eq!(
            r.config.display_shortcuts,
            vec![None, Some("ctrl+alt+cmd+2".parse().unwrap())]
        );
        let r = parse(r#"{"display_shortcuts":["bogus"]}"#);
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert!(r.config.display_shortcuts.is_empty());
    }

    #[test]
    fn custom_size_none_roundtrip() {
        let d = tmp_dir("none");
        let p = d.join("config.json");
        let mut cfg = Config::default();
        cfg.custom_sizes.push(CustomSize {
            name: "半高".into(),
            height: Some(600.0),
            ..Default::default()
        });
        save_atomic(&p, &cfg).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(!text.contains("\"width\""), "{text}");
        assert_eq!(load(&p).config, cfg);
        let n = parse(r#"{"custom_sizes":[{"name":"x","width":null}]}"#);
        assert!(n.warnings.is_empty(), "{:?}", n.warnings);
        assert_eq!(n.config.custom_sizes[0].width, None);
    }

    #[test]
    fn invalid_values_fall_back() {
        let r = parse(
            r#"{"layout":{"gap":-5},"custom_sizes":[{"name":"a","width":0},{"name":"b","position":"middle"},{"name":"c","width":0.5}],"ignored_apps":[1,"a.exe"]}"#,
        );
        assert_eq!(r.config.layout.gap, 0.0);
        assert_eq!(r.config.custom_sizes.len(), 1);
        assert_eq!(r.config.custom_sizes[0].name, "c");
        assert_eq!(r.config.ignored_apps, vec!["a.exe"]);
        assert_eq!(r.warnings.len(), 4, "{:?}", r.warnings);
        let l = parse(r#"{"layout":"x"}"#);
        assert_eq!(l.config.layout, Config::default().layout);
        assert_eq!(l.warnings.len(), 1);
    }

    /// 同一条解析诊断能用于中文日志及英文导入预览。
    #[test]
    fn warnings_in_english() {
        let report = parse(r#"{"switcher":{"show_delay_ms":3000}}"#);
        assert_eq!(
            report.warnings,
            ["switcher.show_delay_ms 取值无效（3000，应为 0～2000），使用 0"]
        );
        assert_eq!(
            report.warnings_in(crate::i18n::Lang::En),
            ["Invalid switcher.show_delay_ms (3000, expected 0–2000). Using 0."]
        );
    }

    /// 每种语言偏好都写出约定的键值，并可无警告地读回。
    #[test]
    fn language_round_trip() {
        for (language, name) in [
            (Language::System, "system"),
            (Language::ZhHans, "zh-Hans"),
            (Language::En, "en"),
        ] {
            let cfg = Config {
                language,
                ..Config::default()
            };
            let text = to_json_string(&cfg);
            assert_eq!(
                serde_json::from_str::<Value>(&text).unwrap()["language"],
                name
            );
            let report = parse(&text);
            assert!(report.warnings.is_empty(), "{:?}", report.warnings);
            assert_eq!(report.config, cfg);
        }
    }

    /// 旧配置保留绑定、自定义尺寸、忽略应用及缺省项，语言默认跟随系统。
    #[test]
    fn legacy_config_without_language() {
        let report = parse(SAMPLE);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(report.config.language, Language::System);
        let mut expected = Config {
            custom_sizes: vec![CustomSize {
                name: "居中 800×600".into(),
                shortcut: Some("ctrl+alt+shift+c".parse().unwrap()),
                width: Some(800.0),
                height: Some(600.0),
                ..CustomSize::default()
            }],
            ignored_apps: vec!["com.example.app".into(), "notepad.exe".into()],
            ..Config::default()
        };
        expected
            .bindings
            .insert(Action::LeftHalf, Some("ctrl+alt+left".parse().unwrap()));
        expected.bindings.insert(Action::AlmostMaximize, None);
        assert_eq!(report.config, expected);
    }

    /// 未知语言或类型不符均回退到跟随系统，并只警告该字段一次。
    #[test]
    fn invalid_language_warns() {
        for invalid in [json!("fr"), json!(3)] {
            let report = parse(&json!({"version": 1, "language": invalid}).to_string());
            assert_eq!(report.config.language, Language::System);
            assert_eq!(
                report.warnings,
                [format!("language 取值无效（{invalid}），按 system 处理")]
            );
        }
    }

    #[test]
    fn menu_icon_defaults_true_and_round_trips() {
        assert!(Config::default().menu_icon);
        let r = parse(r#"{"version":1}"#);
        assert!(r.config.menu_icon);
        let cfg = Config {
            menu_icon: false,
            ..Config::default()
        };
        let back = parse(&to_json_string(&cfg));
        assert!(back.warnings.is_empty(), "{:?}", back.warnings);
        assert!(!back.config.menu_icon);
        let bad = parse(r#"{"version":1,"menu_icon":"x"}"#);
        assert_eq!(bad.warnings.len(), 1, "{:?}", bad.warnings);
        assert!(bad.config.menu_icon);
    }

    /// 自动检查新版本默认开启；可往返；取值不是布尔时告警并按开启处理。
    #[test]
    fn update_check_defaults_true_and_round_trips() {
        assert!(Config::default().update_check);
        assert!(parse(r#"{"version":1}"#).config.update_check);
        let off = Config {
            update_check: false,
            ..Config::default()
        };
        let back = parse(&to_json_string(&off));
        assert!(back.warnings.is_empty(), "{:?}", back.warnings);
        assert!(!back.config.update_check);
        let bad = parse(r#"{"version":1,"update_check":"x"}"#);
        assert_eq!(bad.warnings.len(), 1, "{:?}", bad.warnings);
        assert!(bad.config.update_check);
    }

    #[test]
    fn to_json_string_matches_saved_file() {
        let dir = tmp_dir("to-json-string");
        let path = dir.join("config.json");
        let cfg = Config {
            menu_icon: false,
            ..Config::default()
        };
        save_atomic(&path, &cfg).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            to_json_string(&cfg)
        );
        assert_eq!(
            to_value(&cfg),
            serde_json::from_str::<Value>(&to_json_string(&cfg)).unwrap()
        );
    }

    /// 缺少 hyper 段时为默认值（关闭、点按保留大写锁定、中转键 F20、无转换记录），写出时四个字段齐全。
    #[test]
    fn hyper_defaults_when_missing() {
        let r = parse("{}");
        assert_eq!(r.config.hyper, HyperSettings::default());
        assert_eq!(r.config.hyper.key, None);
        assert_eq!(r.config.hyper.tap, TapAction::CapsLock);
        assert_eq!(r.config.hyper.relay, HyperRelay::F20);
        assert_eq!(
            to_value(&r.config)["hyper"],
            serde_json::json!({"key": null, "tap": "caps_lock", "relay": "f20", "converted": []})
        );
    }

    /// hyper 段的四个字段读入后原样写出。
    #[test]
    fn hyper_settings_round_trip() {
        let text = r#"{"hyper":{"key":"caps_lock","tap":"nothing","relay":"f17","converted":[
            {"target":{"action":"left_half"},"before":"ctrl+shift+cmd+left","after":"ctrl+alt+shift+cmd+left"}]}}"#;
        let r = parse(text);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(r.config.hyper.key, Some(HyperKey::CapsLock));
        assert_eq!(r.config.hyper.tap, TapAction::Nothing);
        assert_eq!(r.config.hyper.relay, HyperRelay::F17);
        assert_eq!(
            r.config.hyper.converted,
            [Converted {
                target: BindingTarget::Action(Action::LeftHalf),
                before: "ctrl+shift+cmd+left".parse().unwrap(),
                after: "ctrl+alt+shift+cmd+left".parse().unwrap(),
            }]
        );
        assert_eq!(
            to_value(&r.config)["hyper"],
            serde_json::from_str::<Value>(text).unwrap()["hyper"]
        );
    }

    /// 非法的键（含本平台不支持的键）、点按动作、中转键与转换记录各退回默认并各记一条警告。
    #[test]
    fn hyper_invalid_values_fall_back() {
        let mut w = Diagnostics::default();
        let v = serde_json::json!({"key": "right_cmd", "tap": "esc", "relay": "f21",
            "converted": [{"target": {"action": "left_half"}, "before": "bad+", "after": "ctrl+alt+shift+cmd+left"}]});
        let h = parse_hyper(Some(&v), true, &mut w);
        assert_eq!(h, HyperSettings::default());
        assert_eq!(w.zh.len(), 4, "{:?}", w.zh);
        let mut w = Diagnostics::default();
        let v = serde_json::json!({"key": "right_cmd"});
        assert_eq!(
            parse_hyper(Some(&v), false, &mut w).key,
            Some(HyperKey::RightCmd)
        );
        assert!(w.zh.is_empty());
        let v = serde_json::json!({"key": "foo"});
        assert_eq!(parse_hyper(Some(&v), false, &mut w).key, None);
        assert_eq!(w.zh.len(), 1);
        let mut w = Diagnostics::default();
        assert_eq!(
            parse_hyper(Some(&serde_json::json!(3)), false, &mut w),
            HyperSettings::default()
        );
        assert_eq!(w.zh.len(), 1);
    }
}
