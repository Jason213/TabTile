//! 快捷键与暂停状态：绑定表、注册结果与冲突、忽略名单、错误提示去重。

use std::collections::HashSet;

use tabtile_core::action::{Action, Command};
use tabtile_core::binding::{command_shortcuts, target_name};
use tabtile_core::config::Config;
use tabtile_core::hyper::{HyperKey, TapAction};
use tabtile_core::i18n::{self, Lang, Localized};
use tabtile_core::shortcut::Shortcut;
use tabtile_core::switcher::{TriggerSpec, plan_triggers};
use tabtile_platform::{
    Display, HotkeyError, HyperPolicy, MenuItem, PlatformError, SwitcherPolicy, WindowKey,
};

/// 注册全局快捷键的宿主；平台实现为 `tabtile_platform::Control`。
pub trait HotkeyHost {
    /// 注册一个快捷键，`id` 会随 `Event::Hotkey` 返回。
    fn register(&mut self, id: u32, sc: &Shortcut) -> Result<(), HotkeyError>;
    /// 注销本程序注册的全部快捷键。
    fn unregister_all(&mut self);
    /// 设置 Hyper Key 的拦截策略（`None` 为关闭）；`Some` 时返回 ✦ 快捷键是否交给拦截层处理（拦截层没在运行，
    /// 或 macOS 的键位映射没写成时为 false，调用方把 ✦ 快捷键照常注册为系统热键）。
    fn set_hyper(&mut self, policy: Option<HyperPolicy>) -> bool;
}

impl HotkeyHost for tabtile_platform::Control {
    fn register(&mut self, id: u32, sc: &Shortcut) -> Result<(), HotkeyError> {
        self.register_hotkey(id, sc)
    }

    fn unregister_all(&mut self) {
        self.unregister_all_hotkeys();
    }

    fn set_hyper(&mut self, policy: Option<HyperPolicy>) -> bool {
        self.set_hyper_policy(policy)
    }
}

/// 设置切换器组合与拦截策略的宿主；平台实现为 `tabtile_platform::Control`。
pub trait SwitcherHost {
    /// 设置 `plan_triggers` 给出的组合，按同样的顺序返回结果。
    fn set_switcher_hotkeys(&mut self, triggers: &[TriggerSpec]) -> Vec<Result<(), HotkeyError>>;
    /// 设置拦截策略（是否启用、例外应用）。
    fn set_switcher_policy(&mut self, policy: &SwitcherPolicy);
    /// 设置鼠标拖动窗口的策略；`None` 为不启用。
    fn set_drag_policy(&mut self, policy: Option<tabtile_platform::DragPolicy>);
    /// 设置鼠标悬停聚焦的策略；`None` 为不启用。
    fn set_hover_focus_policy(&mut self, policy: Option<tabtile_platform::HoverFocusSettings>);
    /// 请求屏幕录制权限（启动时某一套为缩略图且未授权；系统只在第一次弹窗）。
    fn request_screen_capture(&mut self);
    /// macOS 前台应用功能键，空列表时解除映射。
    #[cfg(target_os = "macos")]
    fn set_function_keys(&mut self, rules: &[tabtile_core::function_keys::Rule]);
    /// 预热缩略图截取（启动时某一套为缩略图且已授权）。
    fn prewarm_thumbnails(&mut self);
}

impl SwitcherHost for tabtile_platform::Control {
    fn set_switcher_hotkeys(&mut self, triggers: &[TriggerSpec]) -> Vec<Result<(), HotkeyError>> {
        tabtile_platform::Control::set_switcher_hotkeys(self, triggers)
    }

    fn set_switcher_policy(&mut self, policy: &SwitcherPolicy) {
        tabtile_platform::Control::set_switcher_policy(self, policy);
    }

    fn set_drag_policy(&mut self, policy: Option<tabtile_platform::DragPolicy>) {
        tabtile_platform::Control::set_drag_policy(self, policy);
    }

    fn set_hover_focus_policy(&mut self, policy: Option<tabtile_platform::HoverFocusSettings>) {
        tabtile_platform::Control::set_hover_focus_policy(self, policy);
    }

    #[cfg(target_os = "macos")]
    fn set_function_keys(&mut self, rules: &[tabtile_core::function_keys::Rule]) {
        tabtile_platform::Control::set_function_keys(self, rules);
    }

    fn request_screen_capture(&mut self) {
        tabtile_platform::request_screen_capture();
    }

    fn prewarm_thumbnails(&mut self) {
        tabtile_platform::prewarm_thumbnails();
    }
}

/// 快捷键录制的宿主；平台实现为 `tabtile_platform::Control`。
pub trait RecordHost {
    /// 开始录制，结果以 `Event::Recorded { token, .. }` 送回；建不了抓取时返回错误。
    fn begin_recording(&mut self, token: u32) -> Result<(), PlatformError>;
    /// 在设置窗口前台录入应用功能键，结束时恢复顶行。
    #[cfg(target_os = "macos")]
    fn begin_function_recording(&mut self, token: u32) -> Result<(), PlatformError>;
    /// 结束录制（重复调用无副作用）。
    fn end_recording(&mut self);
}

impl RecordHost for tabtile_platform::Control {
    fn begin_recording(&mut self, token: u32) -> Result<(), PlatformError> {
        tabtile_platform::Control::begin_recording(self, token)
    }

    #[cfg(target_os = "macos")]
    fn begin_function_recording(&mut self, token: u32) -> Result<(), PlatformError> {
        tabtile_platform::Control::begin_function_recording(self, token)
    }

    fn end_recording(&mut self) {
        tabtile_platform::Control::end_recording(self);
    }
}

/// 菜单与常驻界面宿主：整体替换菜单栏（macOS）或托盘（Windows）菜单、提示、退出，以及各屏的编号角标。
pub trait MenuHost {
    fn set_menu(&mut self, items: &[MenuItem]);
    /// 显示或隐藏菜单栏（托盘）图标。
    fn set_menu_icon_visible(&mut self, visible: bool);
    /// 给用户的提示（Windows 托盘气泡通知；macOS 平台层目前只写日志）。
    fn notify(&mut self, body: &str);
    /// 退出常驻程序（当前事件处理完后生效），与菜单栏“退出”相同。
    fn quit(&mut self);
    /// 在每块屏可用区域的左上角显示大号编号：`displays` 的第 i 块（与按键时的编号同序）显示 i + 1，
    /// 尺寸按该屏倍率换算；再次调用整体替换。
    fn show_display_numbers(&mut self, displays: &[Display]);
    /// 隐藏全部编号。
    fn hide_display_numbers(&mut self);
    /// 新版本通知，点击时带回备用发布页 `url`；`Pending` 的结果稍后以 `Event::UpdateNoticeDone` 送回。
    fn notify_update(&mut self, body: &str, url: &str) -> tabtile_platform::Notice;
    /// 后台查询最新发布，完成后恰好投递一次 `Event::ReleaseFetched`。
    fn fetch_release(&mut self, url: &str, user_agent: &str);
    /// 用默认浏览器打开网址。
    fn open_url(&mut self, url: &str);
    /// 用界面语言 `lang` 打开更新窗口，无法启动时返回原因。
    fn show_updater(&mut self, lang: Lang) -> Result<(), String>;
}

impl MenuHost for tabtile_platform::Control {
    fn set_menu(&mut self, items: &[MenuItem]) {
        tabtile_platform::Control::set_menu(self, items);
    }

    fn set_menu_icon_visible(&mut self, visible: bool) {
        tabtile_platform::Control::set_menu_icon_visible(self, visible);
    }

    fn notify(&mut self, body: &str) {
        tabtile_platform::Control::notify(self, body);
    }

    fn quit(&mut self) {
        tabtile_platform::Control::quit(self);
    }

    fn show_display_numbers(&mut self, displays: &[Display]) {
        tabtile_platform::Control::show_display_numbers(self, displays);
    }

    fn hide_display_numbers(&mut self) {
        tabtile_platform::Control::hide_display_numbers(self);
    }

    fn notify_update(&mut self, body: &str, url: &str) -> tabtile_platform::Notice {
        tabtile_platform::Control::notify_update(self, body, url)
    }

    fn fetch_release(&mut self, url: &str, user_agent: &str) {
        tabtile_platform::fetch_release(url, user_agent);
    }

    fn open_url(&mut self, url: &str) {
        tabtile_platform::open_url(url);
    }

    /// 把界面语言交给平台，原样返回更新窗口的启动结果。
    fn show_updater(&mut self, lang: Lang) -> Result<(), String> {
        tabtile_platform::Control::show_updater(self, lang)
    }
}

/// 一套未生效的切换快捷键（正向组合）及其原因。
#[derive(Clone, Debug, PartialEq)]
pub struct SwitcherConflict {
    pub set: usize,
    pub shortcut: Shortcut,
    pub reason: Localized<String>,
}

/// 注册失败的原因文字。
fn host_error_reason(e: HotkeyError) -> Localized<String> {
    match e {
        HotkeyError::Occupied => Localized::render(|lang| i18n::OCCUPIED.text(lang).into()),
        HotkeyError::AltGr(d) => d,
        HotkeyError::UnsupportedKey => {
            Localized::render(|lang| i18n::UNSUPPORTED_KEY.text(lang).into())
        }
        HotkeyError::Unavailable(m) => Localized::render(|lang| m.text(lang).into()),
    }
}

/// 一个未生效的快捷键及其原因。
#[derive(Clone, Debug, PartialEq)]
pub struct Conflict {
    pub cmd: Command,
    pub shortcut: Shortcut,
    pub reason: Localized<String>,
}

/// 常驻程序的快捷键状态。
#[derive(Debug, Default)]
pub struct AppState {
    /// 用户在菜单中暂停了全部快捷键。
    pub paused: bool,
    /// 最近一次应用配置时解析出的界面语言。
    pub lang: Lang,
    /// 当前前台应用（macOS bundle id / Windows 可执行文件名）。
    pub foreground_app: String,
    /// 最近一次同步得到的未生效快捷键。
    pub conflicts: Vec<Conflict>,
    /// 最近一次设置切换器组合得到的未生效的套。
    pub switcher_conflicts: Vec<SwitcherConflict>,
    /// 最近一次同步成功注册的数量。
    pub registered: usize,
    /// 已获得辅助功能授权（macOS；Windows 恒为 true）。未授权时不注册快捷键：注册了也无法调整窗口，反而占用组合键。
    pub trusted: bool,
    /// 已提示过错误的窗口：同一窗口只提示一次。
    notified: HashSet<WindowKey>,
}

/// 快捷键与菜单命令的 id：内置动作为在 `Action::ALL` 中的下标 + 1，“移到第 i 块显示器”为 500 + i，
/// 自定义尺寸为 1000 + 序号；900–999 留给菜单项。
pub fn hotkey_id(cmd: Command) -> u32 {
    match cmd {
        Command::Action(a) => {
            Action::ALL
                .iter()
                .position(|x| *x == a)
                .expect("ALL 含全部动作") as u32
                + 1
        }
        Command::Custom(i) => 1000 + i as u32,
        Command::Display(i) => 500 + i as u32,
    }
}

/// 命令在菜单与提示中的名称：内置动作的本地化名称、自定义尺寸的名称，或“移到第 N 块显示器”。
pub fn command_name(cmd: Command, cfg: &Config, lang: Lang) -> String {
    target_name(cfg, cmd.into(), lang)
}

impl AppState {
    /// 新建初始状态：未暂停、已授权、前台应用未知。
    pub fn new() -> Self {
        AppState {
            trusted: true,
            ..Self::default()
        }
    }

    /// 快捷键是否应处于注册状态：已授权、未暂停，且前台应用不在忽略名单中（不区分大小写，完全相等）。
    pub fn active(&self, cfg: &Config) -> bool {
        self.trusted
            && !self.paused
            && !cfg
                .ignored_apps
                .iter()
                .any(|a| a.eq_ignore_ascii_case(&self.foreground_app))
    }

    /// 按配置重新注册全部快捷键，并重算冲突列表；结果写入日志。
    pub fn sync_hotkeys(&mut self, cfg: &Config, host: &mut impl HotkeyHost) {
        host.unregister_all();
        let mut seen: Vec<(Command, Shortcut)> = Vec::new();
        self.conflicts.clear();
        for (cmd, sc) in command_shortcuts(cfg) {
            match seen.iter().find(|(_, s)| *s == sc) {
                Some((first, _)) => {
                    let reason =
                        Localized::render(|lang| lang.duplicate(&command_name(*first, cfg, lang)));
                    self.conflicts.push(Conflict {
                        cmd,
                        shortcut: sc,
                        reason,
                    });
                }
                None => seen.push((cmd, sc)),
            }
        }
        let active = self.active(cfg);
        // Hyper Key 开启（已授权、未暂停）时，✦ 快捷键交给拦截层识别；拦截层没能运行则照常注册为系统热键。
        // 忽略名单里的应用在前台时 Hyper 仍开着，表为空（按键照样加修饰键转发）。
        let hyper = cfg
            .hyper
            .key
            .filter(|_| self.trusted && !self.paused)
            .map(|key| HyperPolicy {
                key,
                tap_caps_lock: key == HyperKey::CapsLock && cfg.hyper.tap == TapAction::CapsLock,
                relay: cfg.hyper.relay,
                hotkeys: seen
                    .iter()
                    .filter(|(_, sc)| active && sc.is_hyper())
                    .map(|(cmd, sc)| (sc.key, hotkey_id(*cmd)))
                    .collect(),
            });
        let hyper_on = hyper.is_some();
        let hyper_keys = hyper.as_ref().map_or(0, |p| p.hotkeys.len());
        let routed = host.set_hyper(hyper) && hyper_on;
        let hyper_mode = match (hyper_on, routed) {
            (false, _) => "off",
            (true, true) => "on",
            (true, false) => "fallback",
        };
        self.registered = 0;
        if active {
            for (cmd, sc) in seen {
                if routed && sc.is_hyper() {
                    self.registered += 1;
                    continue;
                }
                let reason = match host.register(hotkey_id(cmd), &sc) {
                    Ok(()) => {
                        self.registered += 1;
                        continue;
                    }
                    Err(e) => host_error_reason(e),
                };
                self.conflicts.push(Conflict {
                    cmd,
                    shortcut: sc,
                    reason,
                });
            }
        }
        log::info!(
            "hotkeys: active={active} registered={} conflicts={} hyper={hyper_mode} hyper_keys={hyper_keys}",
            self.registered,
            self.conflicts.len()
        );
        for c in &self.conflicts {
            log::info!(
                "hotkeys: conflict {} {} {}",
                command_name(c.cmd, cfg, Lang::Zh),
                c.shortcut,
                c.reason.zh
            );
        }
    }

    /// 切换器是否启用：已授权且未暂停（布局快捷键的忽略名单不作用于切换器，切换器用例外应用）。
    pub fn switcher_enabled(&self) -> bool {
        self.trusted && !self.paused
    }

    /// 鼠标拖动窗口的策略：配置开启、已授权且未暂停时启用，不触发的应用为布局忽略表。
    pub fn drag_policy(&self, cfg: &Config) -> Option<tabtile_platform::DragPolicy> {
        (cfg.mouse_drag.enabled && self.trusted && !self.paused).then(|| {
            tabtile_platform::DragPolicy {
                move_mods: cfg.mouse_drag.move_mods,
                resize_mods: cfg.mouse_drag.resize_mods,
                ignored_apps: cfg.ignored_apps.clone(),
            }
        })
    }

    /// 鼠标悬停聚焦的策略：配置开启、已授权且未暂停时为配置里的设置，否则为 `None`。
    pub fn hover_focus_policy(&self, cfg: &Config) -> Option<tabtile_platform::HoverFocusSettings> {
        (cfg.hover_focus.enabled && self.trusted && !self.paused).then(|| cfg.hover_focus.clone())
    }

    /// 切换器的拦截策略：是否启用与配置的例外应用。
    pub fn switcher_policy(&self, cfg: &Config) -> SwitcherPolicy {
        SwitcherPolicy {
            enabled: self.switcher_enabled(),
            exceptions: cfg.exceptions.clone(),
        }
    }

    /// 按配置设置切换器组合：布局快捷键优先，与之或与前面的套重复的正向组合记为冲突；
    /// 正向组合注册失败也记为冲突，派生的反向组合失败只写日志。
    pub fn sync_switcher(&mut self, cfg: &Config, host: &mut impl SwitcherHost) {
        let taken: Vec<_> = command_shortcuts(cfg)
            .into_iter()
            .map(|(cmd, sc)| (sc, cmd.into()))
            .collect();
        let (triggers, planned) = plan_triggers(&cfg.switcher.sets, &taken);
        self.switcher_conflicts = planned
            .into_iter()
            .filter_map(|(set, owner)| {
                Some(SwitcherConflict {
                    set,
                    shortcut: cfg.switcher.sets.get(set)?.shortcut,
                    reason: Localized::render(|lang| {
                        lang.duplicate(&target_name(cfg, owner, lang))
                    }),
                })
            })
            .collect();
        let results = host.set_switcher_hotkeys(&triggers);
        for (t, r) in triggers.iter().zip(results) {
            let Err(e) = r else { continue };
            let reason = host_error_reason(e);
            if t.reverse {
                log::warn!("switcher: 反向组合 {} 注册失败：{}", t.shortcut, reason.zh);
            } else {
                self.switcher_conflicts.push(SwitcherConflict {
                    set: t.set,
                    shortcut: t.shortcut,
                    reason,
                });
            }
        }
        log::info!(
            "switcher: triggers={} conflicts={}",
            triggers.len(),
            self.switcher_conflicts.len()
        );
        for c in &self.switcher_conflicts {
            log::info!(
                "switcher: conflict {} {} {}",
                Lang::Zh.switcher_set_name(c.set),
                c.shortcut,
                c.reason.zh
            );
        }
    }

    /// 由快捷键或菜单命令的 id 得到命令；不是动作 id 时返回 `None`。
    pub fn command_for(&self, id: u32) -> Option<Command> {
        match id {
            1..=499 => Action::ALL
                .get(id as usize - 1)
                .map(|a| Command::Action(*a)),
            500..=899 => Some(Command::Display((id - 500) as usize)),
            900..=999 | 0 => None,
            1000.. => Some(Command::Custom((id - 1000) as usize)),
        }
    }

    /// Windows 托盘通知使用界面语言；macOS 的通知入口只写中文日志。
    pub fn notification_lang(&self) -> Lang {
        if cfg!(windows) { self.lang } else { Lang::Zh }
    }

    /// 需要提示用户的错误说明；同一窗口只返回一次，其他错误只记日志。
    pub fn notice_for(&mut self, key: WindowKey, err: &PlatformError) -> Option<String> {
        let msg = match err {
            PlatformError::AccessDenied => i18n::ELEVATED_WINDOW
                .text(self.notification_lang())
                .to_owned(),
            PlatformError::Unsupported(m) => m.text(self.notification_lang()).to_owned(),
            _ => return None,
        };
        self.notified.insert(key).then_some(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::FakeHost;
    use tabtile_core::action::Action;
    use tabtile_core::hyper::{HyperKey, HyperRelay, TapAction};
    use tabtile_core::shortcut::Key;
    use tabtile_platform::HyperPolicy;

    /// 只绑左半（✦←）与右半（⌃⇧⌘→）的配置。
    fn hyper_cfg(key: Option<HyperKey>) -> Config {
        let mut cfg = Config::default();
        cfg.bindings.values_mut().for_each(|v| *v = None);
        cfg.custom_sizes.clear();
        cfg.display_shortcuts.clear();
        cfg.bindings.insert(
            Action::LeftHalf,
            Some("ctrl+alt+shift+cmd+left".parse().unwrap()),
        );
        cfg.bindings.insert(
            Action::RightHalf,
            Some("ctrl+shift+cmd+right".parse().unwrap()),
        );
        cfg.hyper.key = key;
        cfg
    }

    /// Hyper 开启且拦截层在运行：✦ 快捷键交给拦截层、不注册系统热键，仍计入已注册数；中转键随配置下发。
    #[test]
    fn hyper_shortcuts_go_to_policy_not_register() {
        let mut cfg = hyper_cfg(Some(HyperKey::CapsLock));
        cfg.hyper.relay = HyperRelay::F17;
        let mut st = AppState::new();
        let mut host = FakeHost::default();
        st.sync_hotkeys(&cfg, &mut host);
        let left = hotkey_id(Command::Action(Action::LeftHalf));
        let right = hotkey_id(Command::Action(Action::RightHalf));
        assert_eq!(host.registered, [right]);
        assert_eq!(
            host.hyper_policies.last(),
            Some(&Some(HyperPolicy {
                key: HyperKey::CapsLock,
                tap_caps_lock: true,
                relay: HyperRelay::F17,
                hotkeys: vec![(Key::Left, left)],
            }))
        );
        assert_eq!(st.registered, 2);
    }

    /// Hyper 关闭或暂停：撤掉 Hyper 策略；关闭时 ✦ 组合照常注册为系统热键，暂停时全部不注册。
    #[test]
    fn hyper_off_or_paused_registers_normally() {
        let mut st = AppState::new();
        let mut host = FakeHost::default();
        st.sync_hotkeys(&hyper_cfg(None), &mut host);
        assert_eq!(host.registered.len(), 2);
        assert_eq!(host.hyper_policies.last(), Some(&None));
        st.paused = true;
        st.sync_hotkeys(&hyper_cfg(Some(HyperKey::CapsLock)), &mut host);
        assert!(host.registered.is_empty());
        assert_eq!(host.hyper_policies.last(), Some(&None));
    }

    /// 拦截层没能运行时 ✦ 快捷键退回系统热键注册。
    #[test]
    fn hyper_unavailable_falls_back_to_register() {
        let mut st = AppState::new();
        let mut host = FakeHost {
            hyper_unavailable: true,
            ..Default::default()
        };
        st.sync_hotkeys(&hyper_cfg(Some(HyperKey::CapsLock)), &mut host);
        assert_eq!(host.registered.len(), 2);
        assert_eq!(st.registered, 2);
    }

    /// 忽略名单里的应用在前台：布局快捷键不生效，但 Hyper 仍开着（表为空，按键照样加修饰键转发）。
    #[test]
    fn hyper_stays_on_with_empty_table_for_ignored_app() {
        let mut cfg = hyper_cfg(Some(HyperKey::CapsLock));
        cfg.ignored_apps.push("com.example.game".into());
        let mut st = AppState::new();
        st.foreground_app = "com.example.game".into();
        let mut host = FakeHost::default();
        st.sync_hotkeys(&cfg, &mut host);
        assert!(host.registered.is_empty());
        assert_eq!(
            host.hyper_policies.last(),
            Some(&Some(HyperPolicy {
                key: HyperKey::CapsLock,
                tap_caps_lock: true,
                relay: HyperRelay::F20,
                hotkeys: vec![],
            }))
        );
    }

    /// 只有 Hyper 键是大写锁定且点按设为“大写锁定”时才还原大写锁定。
    #[test]
    fn tap_flag_only_for_caps_lock_key() {
        let mut host = FakeHost::default();
        let mut st = AppState::new();
        let mut cfg = hyper_cfg(Some(HyperKey::RightCmd));
        st.sync_hotkeys(&cfg, &mut host);
        let tap = |h: &FakeHost| {
            h.hyper_policies
                .last()
                .unwrap()
                .as_ref()
                .unwrap()
                .tap_caps_lock
        };
        assert!(!tap(&host));
        cfg.hyper.key = Some(HyperKey::CapsLock);
        cfg.hyper.tap = TapAction::Nothing;
        st.sync_hotkeys(&cfg, &mut host);
        assert!(!tap(&host));
    }

    #[test]
    fn pause_unregisters() {
        let cfg = Config::default();
        let mut st = AppState::new();
        let mut host = FakeHost::default();
        st.sync_hotkeys(&cfg, &mut host);
        let n = crate::fakes::default_binding_count();
        assert_eq!((host.registered.len(), st.registered), (n, n));
        st.paused = true;
        st.sync_hotkeys(&cfg, &mut host);
        assert_eq!(
            (host.unregister_calls, host.registered.len(), st.registered),
            (2, 0, 0)
        );
    }

    #[test]
    fn duplicate_and_host_errors_become_conflicts() {
        let mut cfg = Config::default();
        // 与左半的默认快捷键重复。
        let left = cfg.bindings[&Action::LeftHalf];
        cfg.bindings.insert(Action::RightHalf, left);
        let mut st = AppState::new();
        let mut host = FakeHost {
            fail: vec![(
                hotkey_id(Command::Action(Action::Maximize)),
                HotkeyError::AltGr(Localized::render(|_| "x".into())),
            )],
            ..Default::default()
        };
        st.sync_hotkeys(&cfg, &mut host);
        let dup = st
            .conflicts
            .iter()
            .find(|c| c.cmd == Command::Action(Action::RightHalf))
            .expect("重复冲突");
        assert_eq!(dup.reason.zh, "与「左半」重复");
        let alt = st
            .conflicts
            .iter()
            .find(|c| c.cmd == Command::Action(Action::Maximize))
            .expect("AltGr 冲突");
        assert_eq!(alt.reason.zh, "x");
        // 右半重复、最大化注册失败，各少一个。
        assert_eq!(st.registered, crate::fakes::default_binding_count() - 2);
    }

    #[test]
    fn access_denied_notifies_once_per_window() {
        let mut st = AppState::new();
        assert_eq!(
            st.notice_for(1, &PlatformError::AccessDenied).as_deref(),
            Some("无法调整以管理员身份运行的窗口")
        );
        assert_eq!(st.notice_for(1, &PlatformError::AccessDenied), None);
        assert_eq!(
            st.notice_for(2, &PlatformError::Timeout(i18n::EXIT_FULLSCREEN)),
            None
        );
        assert_eq!(
            st.notice_for(3, &PlatformError::Unsupported(i18n::CANNOT_EXIT_FULLSCREEN))
                .as_deref(),
            Some(i18n::CANNOT_EXIT_FULLSCREEN.zh)
        );
    }

    /// “移到第 N 块显示器”的 id 为 500 + 序号，能还原；与动作、自定义尺寸、菜单项的 id 都不相撞。
    #[test]
    fn display_hotkey_ids_round_trip() {
        let st = AppState::new();
        assert_eq!(hotkey_id(Command::Display(2)), 502);
        assert_eq!(st.command_for(502), Some(Command::Display(2)));
        assert_eq!(st.command_for(900), None);
        let ids: Vec<u32> = Action::ALL
            .iter()
            .map(|a| hotkey_id(Command::Action(*a)))
            .chain((0..3).map(|i| hotkey_id(Command::Custom(i))))
            .chain((0..9).map(|i| hotkey_id(Command::Display(i))))
            .collect();
        let unique: HashSet<_> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len());
        assert!(ids.iter().all(|id| !(900..=905).contains(id)));
    }

    /// 显示器快捷键与布局动作重复时记为冲突，原因指向先占用的动作；不重复时注册。
    #[test]
    fn conflicts_cover_display_shortcuts() {
        let left = Config::default().bindings[&Action::LeftHalf];
        let cfg = Config {
            display_shortcuts: vec![None, left, Some("ctrl+alt+shift+9".parse().unwrap())],
            ..Config::default()
        };
        let mut st = AppState::new();
        let mut host = FakeHost::default();
        st.sync_hotkeys(&cfg, &mut host);
        let c = st
            .conflicts
            .iter()
            .find(|c| c.cmd == Command::Display(1))
            .expect("显示器冲突");
        assert_eq!(c.reason.zh, "与「左半」重复");
        assert!(host.registered.contains(&hotkey_id(Command::Display(2))));
    }

    #[test]
    fn hotkey_ids_roundtrip() {
        let st = AppState::new();
        for cmd in [
            Command::Action(Action::ALL[0]),
            Command::Action(Action::ALL[39]),
            Command::Custom(3),
        ] {
            assert_eq!(st.command_for(hotkey_id(cmd)), Some(cmd));
        }
        assert_eq!(hotkey_id(Command::Action(Action::ALL[0])), 1);
        assert_eq!(hotkey_id(Command::Custom(3)), 1003);
        assert_eq!(st.command_for(0), None);
    }
}
