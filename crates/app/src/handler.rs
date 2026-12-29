//! 常驻程序的事件处理：把平台事件转成快捷键同步、布局动作、切换器会话与菜单更新。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use tabtile_core::app_info::APP_ID;
use tabtile_core::binding::{
    BindingTarget, binding_owner, recordable, set_binding_localized, target_name,
};
use tabtile_core::config::Language;
use tabtile_core::config::{Config, LoadSource, parse, save_atomic, to_value};
use tabtile_core::function_keys::Output;
use tabtile_core::i18n::{self, Lang, Localized};
use tabtile_core::switcher::{Input, Style};
use tabtile_ipc::{
    AppInfo, ClientMsg, ConflictInfo, DisplayInfo, LoginState, PROTOCOL, RecordOutcome, Role,
    ServerMsg, SettingsPage, State,
};
use tabtile_platform::{
    Control, Display, Event, Handler, LoginItem, MenuItem, OverlayMouse, WindowKey,
};

use crate::bridge::{Bridge, Inbound};
use crate::menu::{
    self, MENU_ABOUT, MENU_LOGS, MENU_PAUSE, MENU_QUIT, MENU_SCREEN_CAPTURE, MENU_SETTINGS,
    MENU_UPDATE,
};
use crate::pipeline::{RealOps, Session, WindowOps, apply};
use crate::settings_ops::{RealSettingsOps, SettingsOps};
use crate::state::{AppState, HotkeyHost, MenuHost, RecordHost, SwitcherHost};
use crate::switcher::{RealSwitcherOps, SwitcherController, SwitcherOps, SwitcherUi};
use crate::update::{TIMER_UPDATE, Updater};

/// 打开设置的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenSettings {
    /// 设置窗口已连接，让它到最前。
    Raise,
    /// 上次启动的设置进程仍在运行、尚未连上，什么也不做。
    Pending,
    /// 刚启动了设置进程。
    Spawn,
}

#[derive(Debug, Clone, Copy)]
enum RecordTarget {
    Binding(BindingTarget),
    #[cfg(target_os = "macos")]
    FunctionDraft,
}

impl RecordTarget {
    fn is_function(self) -> bool {
        !matches!(self, Self::Binding(_))
    }
}

/// 进行中的录制：发起的设置连接、平台 token、目标与请求序号。
struct Recording {
    conn: u64,
    token: u32,
    target: RecordTarget,
    seq: u64,
}

/// 设置进程所在应用的标识：macOS 与常驻进程同一个应用包，Windows 为设置程序的 exe。前台变为它们时不取消录制。
const SETTINGS_APPS: [&str; 2] = [APP_ID, "tabtile-settings.exe"];

/// macOS 点通知后可能附带一次重新打开请求。按单调毫秒时钟判断是否在点击后两秒内。
fn reopen_follows_notice(clicked_ms: Option<u64>, now_ms: u64) -> bool {
    clicked_ms.is_some_and(|at| now_ms.saturating_sub(at) <= 2_000)
}

/// 按配置解析本次生效的语言。显式偏好无需读取系统语言。
fn configured_language(pref: Language) -> Lang {
    let preferred = if pref == Language::System {
        tabtile_platform::preferred_languages()
    } else {
        Vec::new()
    };
    i18n::resolve(pref, &preferred)
}

/// 常驻程序的事件处理者。
pub struct AppHandler {
    cfg: Config,
    state: AppState,
    session: Session,
    switcher: SwitcherController,
    log_dir: PathBuf,
    /// 上一次实际设置的菜单里是否带屏幕录制提示。
    menu_capture_blocked: bool,
    /// 配置文件（设置窗口的修改写回这里）。
    config_path: PathBuf,
    /// 与设置窗口及第二实例的 IPC。
    bridge: Bridge,
    /// 已握手的连接及其身份。
    peers: HashMap<u64, Role>,
    /// 当前设置窗口的连接（同一时间只服务一个）。
    settings_conn: Option<u64>,
    /// 设置窗口停在显示器页时显示编号所依据的显示器（含倍率，按编号顺序）；未显示为 `None`。
    numbers: Option<Vec<Display>>,
    /// 已被关闭（拒绝或越权）的连接：对端断开前它发来的消息一律忽略，不能重新握手。
    closed: HashSet<u64>,
    /// 上次启动的设置进程。
    settings_pid: Option<u32>,
    /// 设置进程启动期间请求显示的页面：连上并发出状态后再切过去。
    pending_page: Option<SettingsPage>,
    /// 本次 Started 是否还需要判定自动引导；Windows 仅在配置缺失时判定。
    check_welcome_on_start: bool,
    /// IPC 不可用（监听失败）：菜单栏（托盘）图标不论配置都显示，否则没有进入设置的入口。
    force_menu_icon: bool,
    /// 进行中的录制。
    recording: Option<Recording>,
    /// 上一次开始录制用的 token。
    record_token: u32,
    /// 启动时配置文件无法读取的原因；此时运行的是默认配置，原文件须在首次写入前备份。
    unreadable: Option<Localized<String>>,
    /// 无法读取的原文件已备份到的路径。
    unreadable_backup: Option<PathBuf>,
    /// 每天检查一次新版本（记录在配置文件旁的 `update.json`）。
    updater: Updater,
    /// 最近一次更新通知的点击时刻，只供下一次重新打开请求判断。
    notice_click_ms: Option<u64>,
}

impl AppHandler {
    /// 以已加载的配置、文件路径、日志目录和 IPC 端点创建。first_run 表示加载时配置文件不存在。
    pub fn new(
        cfg: Config,
        config_path: PathBuf,
        log_dir: PathBuf,
        bridge: Bridge,
        first_run: bool,
    ) -> Self {
        let mut state = AppState::new();
        state.lang = configured_language(cfg.language);
        let updater = Updater::load(
            config_path.with_file_name("update.json"),
            env!("CARGO_PKG_VERSION"),
        );
        AppHandler {
            cfg,
            state,
            session: Session::new(),
            switcher: SwitcherController::new(),
            log_dir,
            menu_capture_blocked: false,
            config_path,
            bridge,
            peers: HashMap::new(),
            settings_conn: None,
            numbers: None,
            closed: HashSet::new(),
            settings_pid: None,
            pending_page: None,
            check_welcome_on_start: cfg!(target_os = "macos") || first_run,
            force_menu_icon: false,
            recording: None,
            record_token: 0,
            unreadable: None,
            unreadable_backup: None,
            updater,
            notice_click_ms: None,
        }
    }

    /// 启动时为符合安装条件且未指定配置路径的实例开启应用内更新。
    pub fn enable_in_app_update(&mut self) {
        self.updater.enable_in_app();
    }

    /// 启动时配置文件无法读取（`LoadSource::Unreadable`）：当前为默认配置，首次写入前先备份原文件，设置窗口显示说明。
    pub fn config_unreadable(&mut self, reason: Localized<String>) {
        self.unreadable = Some(reason);
    }

    /// 把当前配置写入文件，失败时返回原因。启动时原文件无法读取的，首次写入前先把原文件原样复制为
    /// `<文件名>.unreadable`；复制失败则不写，保留原文件（原文件已不存在时没有可保护的内容，直接写）。
    fn save(&mut self) -> Option<String> {
        if self.unreadable.is_some() && self.unreadable_backup.is_none() {
            let name = self.config_path.file_name().map_or_else(
                || "config.json".into(),
                |n| n.to_string_lossy().into_owned(),
            );
            let backup = self
                .config_path
                .with_file_name(format!("{name}.unreadable"));
            match std::fs::copy(&self.config_path, &backup) {
                Ok(_) => {
                    log::info!("config: unreadable backup={}", backup.display());
                    self.unreadable_backup = Some(backup);
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound && !self.config_path.exists() => {}
                Err(e) => {
                    log::warn!("config: unreadable backup failed {e}");
                    return Some(self.state.lang.unreadable_save(e));
                }
            }
        }
        save_atomic(&self.config_path, &self.cfg).err().map(|e| {
            log::warn!("ipc: save failed {e}");
            e.to_string()
        })
    }

    /// IPC 不可用（监听失败）：之后菜单栏图标始终显示。
    pub fn ipc_unavailable(&mut self) {
        self.force_menu_icon = true;
    }

    /// 启动完成：记下授权状态，注册布局快捷键与切换器组合，下发切换器策略。
    /// 某一套为缩略图时，未授权则请求一次屏幕录制权限，已授权则预热截取。
    fn started(
        &mut self,
        trusted: bool,
        ops: &impl SwitcherOps,
        host: &mut (impl HotkeyHost + SwitcherHost + SwitcherUi + MenuHost),
    ) {
        if uses_thumbnails(&self.cfg) {
            ensure_capture(ops, host);
        }
        host.set_menu_icon_visible(self.cfg.menu_icon || self.force_menu_icon);
        self.state.trusted = trusted;
        self.state.sync_hotkeys(&self.cfg, host);
        self.apply_policy(host);
        if !self.state.switcher_enabled() {
            // 停用时平台只记下组合（启用后再实际注册），菜单仍显示与布局快捷键重复等规划阶段的冲突。
            self.state.sync_switcher(&self.cfg, host);
        }
        // 启动后在后台先取一次图标：第一次打开切换器时不必先画占位文字。
        self.switcher.prefetch_icons(ops);
        self.updater.on_started(host);
        // 上次因托盘图标隐藏没能提醒的新版本，重启后补上。
        self.updater
            .notify_if_new(self.cfg.update_check, self.state.lang, host);
    }

    /// 处理更新事件及系统的重新打开请求，其余事件原样返回。
    /// `now` 为每日检查使用的 Unix 秒，`now_ms` 为通知点击与重新打开共用的单调毫秒时钟。
    /// 版本或入口发生变化时把 `refresh` 置为 true，同步菜单与设置窗口。
    fn update_event(
        &mut self,
        event: Event,
        now: u64,
        now_ms: u64,
        sops: &impl SettingsOps,
        host: &mut (impl MenuHost + SwitcherUi),
        refresh: &mut bool,
    ) -> Option<Event> {
        match event {
            Event::Timer(TIMER_UPDATE) => self.updater.on_tick(self.cfg.update_check, now, host),
            Event::ReleaseFetched(result) => {
                self.updater.on_fetched(result, now);
                self.updater
                    .notify_if_new(self.cfg.update_check, self.state.lang, host);
                *refresh = true;
            }
            Event::UpdateNoticeDone(settled) => self.updater.on_notice_done(settled),
            Event::UpdateNoticeClicked(url) => {
                self.notice_click_ms = Some(now_ms);
                *refresh |=
                    self.updater
                        .open_notice(self.cfg.update_check, &url, self.state.lang, host);
            }
            Event::UpdateSkipped(version) => *refresh |= self.updater.on_skipped(&version),
            Event::Reopen if reopen_follows_notice(self.notice_click_ms.take(), now_ms) => {
                log::info!("app: 忽略点击更新通知附带的重新打开请求");
            }
            Event::Reopen => {
                log::info!("app: reopen");
                if let Err(e) = self.open_settings(sops, None) {
                    let lang = self.state.notification_lang();
                    host.notify(&lang.open_failed(e.get(lang)));
                }
            }
            Event::QuitForUpdate => host.quit(),
            Event::Menu {
                id: MENU_UPDATE, ..
            } => {
                *refresh |= self
                    .updater
                    .open(self.cfg.update_check, self.state.lang, host);
            }
            other => return Some(other),
        }
        None
    }

    /// 下发切换器拦截策略，并同步控制器的启用状态（停用时结束进行中的会话）。
    /// 启用时重新设置切换器组合：停用期间平台不实际注册，启用后才能拿到实际的注册结果（冲突进菜单）。
    fn apply_policy(&mut self, host: &mut (impl SwitcherHost + SwitcherUi)) {
        host.set_switcher_policy(&self.state.switcher_policy(&self.cfg));
        host.set_drag_policy(self.state.drag_policy(&self.cfg));
        host.set_hover_focus_policy(self.state.hover_focus_policy(&self.cfg));
        // 现有 Hyper 使用全局 HID 表，不能与按设备写入同时启用。
        #[cfg(target_os = "macos")]
        host.set_function_keys(
            if self.state.trusted && !self.state.paused && self.cfg.hyper.key.is_none() {
                &self.cfg.function_keys
            } else {
                &[]
            },
        );
        let enabled = self.state.switcher_enabled();
        self.switcher.set_enabled(enabled, host);
        if enabled && self.recording.is_none() {
            self.state.sync_switcher(&self.cfg, host);
        }
    }

    /// 前台应用变化（同时带上当前授权状态，用户可能刚在系统设置中授权）；
    /// 布局快捷键或切换器的启用状态因此变化时重新同步并返回 true（需要刷新菜单）。
    fn foreground_app(
        &mut self,
        app: String,
        trusted: bool,
        ops: &impl SwitcherOps,
        host: &mut (impl HotkeyHost + SwitcherHost + SwitcherUi),
    ) -> bool {
        self.switcher.on_foreground_app(&app, ops);
        let was = self.state.active(&self.cfg);
        let was_switcher = self.state.switcher_enabled();
        self.state.foreground_app = app;
        self.state.trusted = trusted;
        let changed = was != self.state.active(&self.cfg);
        if changed {
            self.state.sync_hotkeys(&self.cfg, host);
        }
        let switcher_changed = was_switcher != self.state.switcher_enabled();
        if switcher_changed {
            self.apply_policy(host);
        }
        changed || switcher_changed
    }

    /// 菜单暂停或恢复全部快捷键：重新同步布局快捷键并更新切换器策略。
    fn toggle_pause(
        &mut self,
        ops: &impl SwitcherOps,
        sops: &impl SettingsOps,
        host: &mut (impl HotkeyHost + SwitcherHost + SwitcherUi + MenuHost + RecordHost),
    ) {
        self.state.paused = !self.state.paused;
        if self.state.paused && self.function_recording() {
            self.cancel_record_for_request(ops, sops, host);
        } else {
            self.resync(host);
            self.apply_policy(host);
        }
    }

    fn function_recording(&self) -> bool {
        self.recording
            .as_ref()
            .is_some_and(|r| r.target.is_function())
    }

    /// 切换器事件交给控制器；不是切换器事件时原样返回。`now_ms` 为处理时刻（`now_ms` 时钟），定时器与标签结果按它判定截止。
    fn switcher_event(
        &mut self,
        event: Event,
        now_ms: u64,
        ops: &impl SwitcherOps,
        ui: &mut impl SwitcherUi,
    ) -> Option<Event> {
        let (cfg, sw) = (&self.cfg, &mut self.switcher);
        match event {
            Event::SwitcherOpen {
                set,
                reverse,
                at_ms,
            } => sw.on_open((cfg, self.state.lang), set, reverse, at_ms, ops, ui),
            Event::SessionKey { key, repeat, at_ms } => sw.on_input(
                cfg,
                Input::Key {
                    key,
                    repeat,
                    now_ms: at_ms,
                },
                ops,
                ui,
            ),
            Event::HoldReleased => sw.on_input(cfg, Input::HoldReleased, ops, ui),
            Event::SessionAborted => sw.on_aborted(ui),
            Event::Overlay(m) => {
                let input = match m {
                    OverlayMouse::Moved => Input::MouseMoved,
                    OverlayMouse::Hover(i) => Input::Hover(i),
                    OverlayMouse::Click(i) => Input::Click(i),
                    OverlayMouse::ClickOutside => Input::ClickOutside,
                    OverlayMouse::Scroll(rows) => {
                        sw.on_scroll(rows, ui);
                        return None;
                    }
                };
                sw.on_input(cfg, input, ops, ui)
            }
            Event::CaptureAccess { session, granted } => sw.on_capture_access(session, granted),
            Event::Timer(token) => sw.on_timer(cfg, token, now_ms, ops, ui),
            Event::IconsReady(batch) => sw.on_icons(batch, ops, ui),
            Event::TabsRead(data) => sw.on_tabs_read(cfg, data, now_ms, ops, ui),
            Event::TabClosed(data) => sw.on_tab_closed(cfg, data, now_ms, ops, ui),
            Event::TabSwitched(key) => sw.on_tab_switched(key, ops),
            Event::WindowsChanged => sw.on_windows_changed(cfg, ops, ui),
            Event::WindowGone(key) => sw.on_window_gone(key, cfg, ops, ui),
            Event::AppExited(pid) => sw.on_app_exited(pid, cfg, ops, ui),
            Event::ScreenLocked(locked) => sw.on_screen_locked(locked, ui),
            other => return Some(other),
        }
        None
    }

    /// 重新同步快捷键（暂停切换、键盘布局变化）。
    fn resync(&mut self, host: &mut impl HotkeyHost) {
        self.state.sync_hotkeys(&self.cfg, host);
    }

    /// 键盘布局变化：布局快捷键与切换器组合都重新设置（AltGr 冲突随布局集合增减），结果进菜单。
    fn layout_changed(&mut self, host: &mut (impl HotkeyHost + SwitcherHost)) {
        self.resync(host);
        self.state.sync_switcher(&self.cfg, host);
    }

    /// 焦点窗口变化：换了窗口时清空连按记录，并记为切换器的最近使用。
    fn focus_changed(&mut self, key: Option<WindowKey>, ui: &mut impl SwitcherUi) {
        self.session.repeat.focus_changed(key);
        self.switcher.on_focus(key, ui);
    }

    /// 当前菜单内容。
    fn menu(&self) -> Vec<MenuItem> {
        let update = self
            .updater
            .available(self.cfg.update_check)
            .map(|(v, _)| v.to_string());
        menu::build(
            &self.cfg,
            &self.state,
            cfg!(target_os = "macos"),
            self.state.trusted,
            self.menu_capture_blocked,
            update.as_deref(),
            self.updater.in_app(),
        )
    }

    /// 每个事件处理完后的统一出口：需要刷新（`refresh`），或屏幕录制提示与上一次实际设置的菜单不同时，重建菜单。
    fn sync_menu(&mut self, refresh: bool, ops: &impl SwitcherOps, host: &mut impl MenuHost) {
        let blocked = self.switcher.capture_blocked(&self.cfg, ops);
        if refresh || blocked != self.menu_capture_blocked {
            self.menu_capture_blocked = blocked;
            host.set_menu(&self.menu());
        }
    }

    /// 处理全局快捷键 `id`。快捷键未启用时到达的（例如刚切入忽略名单中的应用、注销尚未完成）不执行动作。
    fn hotkey<O: WindowOps>(&mut self, ops: &O, focused: Option<O::W>, id: u32) -> Option<String> {
        if !self.state.active(&self.cfg) {
            log::info!("快捷键 {id} 到达时未启用（暂停、忽略应用或未授权），不执行");
            return None;
        }
        self.on_hotkey(ops, focused, id)
    }

    /// 对焦点窗口执行快捷键或菜单命令 `id`；需要提示用户时返回提示文字。
    pub fn on_hotkey<O: WindowOps>(
        &mut self,
        ops: &O,
        focused: Option<O::W>,
        id: u32,
    ) -> Option<String> {
        let cmd = self.state.command_for(id)?;
        let Some(w) = focused else {
            log::info!("{cmd:?}: 无可调整的窗口");
            return None;
        };
        match apply(ops, &w, cmd, &self.cfg, &mut self.session) {
            Ok(r) => {
                log::info!(
                    "{cmd:?}: {:?} before={:?} target={:?} after={:?}",
                    r.outcome,
                    r.before,
                    r.target,
                    r.after
                );
                None
            }
            Err(e) => {
                log::warn!("{cmd:?}: {e}");
                // 提示按窗口去重；错误路径上重新读取窗口身份，读不到时不提示
                let key = ops.info(&w).ok()?.key;
                self.state.notice_for(key, &e)
            }
        }
    }
}

impl Handler for AppHandler {
    /// 在主线程派发平台事件，按处理结果通过 `ctl` 同步菜单并通知设置窗口。
    fn handle(&mut self, event: Event, ctl: &mut Control) {
        let mut refresh_menu = false;
        let now_ms = tabtile_platform::now_ms();
        // 检查新版本与切换器消费了的事件（返回 None）同样经过下面的菜单统一出口。
        let event = self
            .update_event(
                event,
                unix_now(),
                now_ms,
                &RealSettingsOps,
                ctl,
                &mut refresh_menu,
            )
            .and_then(|e| self.switcher_event(e, now_ms, &RealSwitcherOps, ctl));
        if let Some(event) = event {
            match event {
                Event::Started => {
                    self.on_started(&RealSwitcherOps, &RealSettingsOps, ctl);
                    refresh_menu = true;
                }
                Event::Menu {
                    id: MENU_SETTINGS, ..
                } => {
                    if let Err(e) = self.open_settings(&RealSettingsOps, None) {
                        let lang = self.state.notification_lang();
                        ctl.notify(&lang.open_failed(e.get(lang)));
                    }
                }
                Event::Hotkey(id) => {
                    if let Some(msg) = self.hotkey(&RealOps, tabtile_platform::focused_window(), id)
                    {
                        ctl.notify(&msg);
                    }
                }
                Event::Menu { id: MENU_PAUSE, .. } => {
                    self.toggle_pause(&RealSwitcherOps, &RealSettingsOps, ctl);
                    refresh_menu = true;
                }
                Event::Menu { id: MENU_QUIT, .. } => ctl.quit(),
                Event::Menu { id: MENU_LOGS, .. } => tabtile_platform::open_path(&self.log_dir),
                Event::Menu { id: MENU_ABOUT, .. } => {
                    // “关于”放在设置窗口里（含 Slint 免版税许可要求的 AboutSlint 署名）。
                    if let Err(e) = self.open_settings(&RealSettingsOps, Some(SettingsPage::About))
                    {
                        let lang = self.state.notification_lang();
                        ctl.notify(&lang.open_failed(e.get(lang)));
                    }
                }
                Event::Menu {
                    id: MENU_SCREEN_CAPTURE,
                    ..
                } => tabtile_platform::open_screen_capture_settings(),
                Event::Menu { id, target } => {
                    if let Some(msg) = self.on_hotkey(&RealOps, target, id) {
                        ctl.notify(&msg);
                    }
                }
                Event::ForegroundApp(app) => {
                    refresh_menu = self.on_foreground(
                        app,
                        RealSettingsOps.accessibility_trusted(false),
                        &RealSwitcherOps,
                        &RealSettingsOps,
                        ctl,
                    )
                }
                Event::FocusChanged(key) => self.focus_changed(key, ctl),
                Event::IpcWake => self.drain(&RealSwitcherOps, &RealSettingsOps, ctl),
                Event::Recorded {
                    token,
                    shortcut,
                    hyper,
                } => self.on_recorded(
                    token,
                    shortcut.map(Output::Shortcut),
                    hyper,
                    &RealSwitcherOps,
                    &RealSettingsOps,
                    ctl,
                ),
                #[cfg(target_os = "macos")]
                Event::ExtendedFunctionRecorded {
                    token,
                    modifiers,
                    number,
                } => self.on_recorded(
                    token,
                    Some(Output::Extended(modifiers, number)),
                    false,
                    &RealSwitcherOps,
                    &RealSettingsOps,
                    ctl,
                ),
                Event::KeyboardLayoutChanged => {
                    self.layout_changed(ctl);
                    refresh_menu = true;
                }
                // 检查新版本的事件已由 update_event 处理，切换器事件已由 switcher_event 交给控制器。
                Event::ReleaseFetched(_)
                | Event::UpdateNoticeDone(_)
                | Event::UpdateNoticeClicked(_)
                | Event::UpdateSkipped(_)
                | Event::Reopen
                | Event::QuitForUpdate
                | Event::SwitcherOpen { .. }
                | Event::SessionKey { .. }
                | Event::HoldReleased
                | Event::SessionAborted
                | Event::Overlay(_)
                | Event::Timer(_)
                | Event::IconsReady(_)
                | Event::WindowsChanged
                | Event::WindowGone(_)
                | Event::AppExited(_)
                | Event::ScreenLocked(_)
                | Event::CaptureAccess { .. }
                | Event::TabsRead(_)
                | Event::TabClosed(_)
                | Event::TabSwitched(_) => {}
            }
        }
        self.finish_event(refresh_menu, &RealSwitcherOps, &RealSettingsOps, ctl);
    }
}

/// 当前 Unix 时间（秒）；系统时钟早于 1970 年时为 0。
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// 是否有一套为缩略图样式。
fn uses_thumbnails(cfg: &Config) -> bool {
    cfg.switcher
        .sets
        .iter()
        .any(|s| s.style == Style::Thumbnails)
}

/// 缩略图样式需要屏幕录制：未授权则请求一次（系统只在第一次弹窗），已授权则预热截取。
fn ensure_capture(ops: &impl SwitcherOps, host: &mut impl SwitcherHost) {
    if ops.screen_capture_allowed() {
        host.prewarm_thumbnails();
    } else {
        host.request_screen_capture();
    }
}

/// 设置窗口与第二实例经 IPC 的请求。
impl AppHandler {
    /// 启动完成：照常启动，再处理主窗口建立前已到达的 IPC 消息（Windows 上那时的唤醒会丢失）。
    fn on_started(
        &mut self,
        ops: &impl SwitcherOps,
        sops: &impl SettingsOps,
        host: &mut (impl HotkeyHost + SwitcherHost + SwitcherUi + MenuHost + RecordHost),
    ) {
        // 先让系统登记应用，使引导中的开关可以在辅助功能列表中找到。
        self.started(sops.accessibility_trusted(true), ops, host);
        self.drain(ops, sops, host);
        if std::mem::take(&mut self.check_welcome_on_start)
            && (cfg!(windows) || !self.state.trusted)
        {
            log::info!("settings: startup welcome");
            if let Err(e) = self.open_settings(sops, Some(SettingsPage::Welcome)) {
                let lang = self.state.notification_lang();
                host.notify(&lang.open_failed(e.get(lang)));
            }
        }
    }

    /// 每个事件处理完后的统一出口：刷新菜单；需要刷新时（暂停、授权或前台变化、键盘布局变化）向设置窗口推送状态。
    fn finish_event(
        &mut self,
        refresh: bool,
        ops: &impl SwitcherOps,
        sops: &impl SettingsOps,
        host: &mut impl MenuHost,
    ) {
        self.sync_menu(refresh, ops, host);
        if refresh {
            self.push_state(None, ops, sops);
        }
    }

    /// 取完入站队列并逐条处理。
    fn drain(
        &mut self,
        ops: &impl SwitcherOps,
        sops: &impl SettingsOps,
        host: &mut (impl HotkeyHost + SwitcherHost + SwitcherUi + MenuHost + RecordHost),
    ) {
        for inbound in self.bridge.drain() {
            match inbound {
                Inbound::Msg { conn, msg } => self.on_client(conn, msg, ops, sops, host),
                Inbound::Disconnected { conn } => self.on_disconnect(conn, sops, host),
            }
        }
    }

    /// 处理连接 `conn` 的一条消息：先握手，再按身份分派。
    fn on_client(
        &mut self,
        conn: u64,
        msg: ClientMsg,
        ops: &impl SwitcherOps,
        sops: &impl SettingsOps,
        host: &mut (impl HotkeyHost + SwitcherHost + SwitcherUi + MenuHost + RecordHost),
    ) {
        if self.closed.contains(&conn) {
            return;
        }
        match self.peers.get(&conn).copied() {
            None => self.on_hello(conn, msg, ops, sops),
            Some(Role::Launcher) => match msg {
                ClientMsg::OpenSettings => {
                    let reply = match self.open_settings(sops, None) {
                        Ok(_) => ServerMsg::Opened,
                        Err(e) => {
                            // 转发方没有界面，失败原因由常驻进程提示给用户。
                            let lang = self.state.notification_lang();
                            host.notify(&lang.open_failed(e.get(lang)));
                            ServerMsg::Error {
                                message: self.state.lang.open_failed(e.get(self.state.lang)),
                            }
                        }
                    };
                    self.bridge.send(conn, reply);
                }
                _ => self.drop_conn(conn),
            },
            Some(Role::Settings) => self.on_settings_msg(conn, msg, ops, sops, host),
        }
    }

    /// 未握手连接的第一条消息：必须是版本一致的 `Hello`，否则只回本端版本后关闭。
    fn on_hello(
        &mut self,
        conn: u64,
        msg: ClientMsg,
        ops: &impl SwitcherOps,
        sops: &impl SettingsOps,
    ) {
        self.bridge
            .send(conn, ServerMsg::Hello { protocol: PROTOCOL });
        let ClientMsg::Hello { protocol, role } = msg else {
            log::info!("ipc: rejected connection protocol=-");
            self.drop_conn(conn);
            return;
        };
        if protocol != PROTOCOL {
            log::info!("ipc: rejected connection protocol={protocol}");
            self.drop_conn(conn);
            return;
        }
        match role {
            Role::Launcher => {
                log::info!("ipc: connected role=launcher");
                self.peers.insert(conn, Role::Launcher);
            }
            Role::Settings => match self.settings_conn {
                Some(old) => {
                    self.bridge.send(old, ServerMsg::Raise { page: None });
                    self.bridge.send(
                        conn,
                        ServerMsg::Error {
                            message: i18n::SETTINGS_ALREADY_OPEN.text(self.state.lang).into(),
                        },
                    );
                    self.drop_conn(conn);
                }
                None => {
                    log::info!("ipc: connected role=settings");
                    self.peers.insert(conn, Role::Settings);
                    self.settings_conn = Some(conn);
                    self.push_state(None, ops, sops);
                    if let Some(page) = self.pending_page.take() {
                        self.bridge
                            .send(conn, ServerMsg::Raise { page: Some(page) });
                    }
                }
            },
        }
    }

    /// 关闭连接并忘掉它；对端断开前它后续的消息一律忽略。
    fn drop_conn(&mut self, conn: u64) {
        self.peers.remove(&conn);
        if self.settings_conn == Some(conn) {
            self.settings_conn = None;
        }
        self.closed.insert(conn);
        self.bridge.close(conn);
    }

    /// 设置窗口的配置修改请求回带 `ack` 的状态；安装请求只在入口变化时推送状态。
    fn on_settings_msg(
        &mut self,
        conn: u64,
        msg: ClientMsg,
        ops: &impl SwitcherOps,
        sops: &impl SettingsOps,
        host: &mut (impl HotkeyHost + SwitcherHost + SwitcherUi + MenuHost + RecordHost),
    ) {
        let error = |b: &Bridge, message: String| b.send(conn, ServerMsg::Error { message });
        match msg {
            ClientMsg::Hello { .. } | ClientMsg::OpenSettings => {}
            ClientMsg::GetState => {
                let trusted = sops.accessibility_trusted(false);
                if trusted != self.state.trusted {
                    self.state.trusted = trusted;
                    if !trusted && self.function_recording() {
                        self.cancel_record_for_request(ops, sops, host);
                    } else {
                        self.resync_all(host);
                    }
                    self.sync_menu(true, ops, host);
                }
                self.push_state(None, ops, sops);
                // 显示器页每秒取一次状态：编号显示期间顺带核对排布与倍率，变了才重画。
                if let Some(shown) = &self.numbers {
                    let now = ops.displays();
                    if &now != shown {
                        host.show_display_numbers(&now);
                        self.numbers = Some(now);
                    }
                }
            }
            ClientMsg::ShowDisplayNumbers { on } => {
                if on {
                    let displays = ops.displays();
                    host.show_display_numbers(&displays);
                    self.numbers = Some(displays);
                } else if self.numbers.take().is_some() {
                    host.hide_display_numbers();
                }
            }
            ClientMsg::Apply { seq, config } => {
                self.cancel_record_for_request(ops, sops, host);
                let mut report = parse(&config.to_string());
                // 旧设置进程没有这个字段。新进程通过显式空数组清空，导入仍完整替换。
                if config.get("function_keys").is_none() {
                    report
                        .config
                        .function_keys
                        .clone_from(&self.cfg.function_keys);
                }
                if report.source != LoadSource::Parsed || !report.warnings.is_empty() {
                    log::info!("ipc: apply rejected {}", report.warnings.join("；"));
                    let reason = report
                        .warnings_in(self.state.lang)
                        .join(i18n::SEPARATOR.text(self.state.lang));
                    error(&self.bridge, reason);
                } else if let Some(e) = self.apply_config(report.config, true, ops, host) {
                    error(&self.bridge, self.state.lang.save_failed(e));
                }
                self.push_state(Some(seq), ops, sops);
            }
            ClientMsg::Import { seq, config } => {
                self.cancel_record_for_request(ops, sops, host);
                let report = parse(&config.to_string());
                if report.source != LoadSource::Parsed {
                    error(
                        &self.bridge,
                        self.state.lang.import_failed(
                            &report
                                .warnings_in(self.state.lang)
                                .join(i18n::SEPARATOR.text(self.state.lang)),
                        ),
                    );
                } else {
                    match self.backup() {
                        Err(e) => error(&self.bridge, self.state.lang.backup_failed(e)),
                        Ok(backup) => {
                            if let Some(path) = backup {
                                log::info!("ipc: import backup={}", path.display());
                            }
                            if let Some(e) = self.apply_config(report.config, true, ops, host) {
                                error(&self.bridge, self.state.lang.save_failed(e));
                            }
                        }
                    }
                }
                self.push_state(Some(seq), ops, sops);
            }
            ClientMsg::Record { seq, target } => {
                self.start_record(conn, seq, RecordTarget::Binding(target), ops, sops, host)
            }
            #[cfg(target_os = "macos")]
            ClientMsg::RecordFunction { seq } => {
                self.start_record(conn, seq, RecordTarget::FunctionDraft, ops, sops, host)
            }
            ClientMsg::Bind {
                seq,
                target,
                shortcut,
            } => {
                let outcome = match (
                    self.record_refusal(RecordTarget::Binding(target)),
                    shortcut.parse(),
                ) {
                    (Some(reason), _) => (
                        RecordOutcome::Rejected {
                            shortcut: None,
                            reason: reason.into(),
                        },
                        None,
                    ),
                    (None, Ok(sc)) => self.judge(target, sc, ops, host),
                    (None, Err(_)) => (
                        RecordOutcome::Rejected {
                            shortcut: Some(shortcut),
                            reason: i18n::UNKNOWN_SHORTCUT.text(self.state.lang).into(),
                        },
                        None,
                    ),
                };
                self.reply_record(conn, seq, outcome, ops, sops);
            }
            ClientMsg::CancelRecord => self.cancel_record_for_request(ops, sops, host),
            ClientMsg::ListApps => {
                let apps = sops.running_apps().into_iter().map(app_info).collect();
                self.bridge.send(conn, ServerMsg::Apps { apps });
            }
            ClientMsg::AppFromPath { path } => {
                let app = sops.app_from_path(Path::new(&path)).map(app_info);
                self.bridge.send(conn, ServerMsg::AppFound { app });
            }
            ClientMsg::SetLoginItem { seq, enabled } => {
                if let Err(e) = sops.set_login_item(enabled) {
                    error(
                        &self.bridge,
                        self.state.lang.login_failed(&e.message(self.state.lang)),
                    );
                }
                self.push_state(Some(seq), ops, sops);
            }
            ClientMsg::OpenPermissionSettings { which } => sops.open_permission(which),
            ClientMsg::InstallUpdate => {
                if self
                    .updater
                    .open(self.cfg.update_check, self.state.lang, host)
                {
                    self.finish_event(true, ops, sops, host);
                }
            }
            ClientMsg::Quit => {
                log::info!("ipc: quit requested");
                host.quit();
            }
        }
    }

    /// 连接断开：该设置窗口正在录制时取消录制并恢复快捷键（不再发送消息）。
    fn on_disconnect(
        &mut self,
        conn: u64,
        sops: &impl SettingsOps,
        host: &mut (impl HotkeyHost + SwitcherHost + SwitcherUi + MenuHost + RecordHost),
    ) {
        if self.recording.as_ref().is_some_and(|r| r.conn == conn) {
            self.end_record(sops, host);
            log::info!("ipc: record cancelled reason=disconnect");
        }
        self.closed.remove(&conn);
        if self.peers.remove(&conn).is_some() {
            log::info!("ipc: disconnected");
        }
        if self.settings_conn == Some(conn) {
            self.settings_conn = None;
            if self.numbers.take().is_some() {
                host.hide_display_numbers();
            }
        }
    }

    /// 导入前把现有配置文件的原始字节复制为同目录的 `<文件名>.before-import`；文件不存在时不备份。
    fn backup(&self) -> std::io::Result<Option<PathBuf>> {
        if !self.config_path.exists() {
            return Ok(None);
        }
        let mut name = self
            .config_path
            .file_name()
            .unwrap_or_default()
            .to_os_string();
        name.push(".before-import");
        let dest = self.config_path.with_file_name(name);
        std::fs::copy(&self.config_path, &dest)?;
        Ok(Some(dest))
    }

    /// 换上整份新配置并立即生效：会话打开时按取消结束，重新同步快捷键、切换器、菜单栏图标与菜单；
    /// 新出现缩略图样式时请求屏幕录制或预热；`persist` 时写入配置文件，写入失败返回原因（新配置仍生效）。
    fn apply_config(
        &mut self,
        cfg: Config,
        persist: bool,
        ops: &impl SwitcherOps,
        host: &mut (impl HotkeyHost + SwitcherHost + SwitcherUi + MenuHost),
    ) -> Option<String> {
        self.switcher.cancel(host);
        let had_thumbnails = uses_thumbnails(&self.cfg);
        self.state.lang = configured_language(cfg.language);
        // 布局快捷键先注册、切换器组合后设置：组合从切换器换给布局动作时，先放开切换器的旧组合，否则注册不上。
        if self.cfg.switcher.sets != cfg.switcher.sets {
            host.set_switcher_hotkeys(&[]);
        }
        self.cfg = cfg;
        self.resync_all(host);
        host.set_menu_icon_visible(self.cfg.menu_icon || self.force_menu_icon);
        if !had_thumbnails && uses_thumbnails(&self.cfg) {
            ensure_capture(ops, host);
        }
        // 托盘图标重新显示或重新打开自动检查后，补上没能提醒的新版本。
        self.updater
            .notify_if_new(self.cfg.update_check, self.state.lang, host);
        self.sync_menu(true, ops, host);
        log::info!(
            "ipc: apply ok registered={} conflicts={}",
            self.state.registered,
            self.state.conflicts.len() + self.state.switcher_conflicts.len()
        );
        if !persist {
            return None;
        }
        self.save()
    }

    /// 当前状态：配置、各绑定的未生效原因、授权、登录项、应用显示名，以及按编号顺序的显示器（外框与是否主屏）。
    fn state(&self, ops: &impl SwitcherOps, sops: &impl SettingsOps) -> State {
        let layout = self.state.conflicts.iter().map(|c| ConflictInfo {
            target: c.cmd.into(),
            shortcut: c.shortcut.to_string(),
            reason: c.reason.get(self.state.lang).clone(),
        });
        let switcher = self.state.switcher_conflicts.iter().map(|c| ConflictInfo {
            target: BindingTarget::SwitcherSet(c.set),
            shortcut: c.shortcut.to_string(),
            reason: c.reason.get(self.state.lang).clone(),
        });
        let login_item = match sops.login_item() {
            Ok(LoginItem::Off) => LoginState::Off,
            Ok(LoginItem::On) => LoginState::On,
            Ok(LoginItem::NeedsApproval) => LoginState::NeedsApproval,
            Err(e) => LoginState::Error {
                message: e.message(self.state.lang),
            },
        };
        let ids = self.cfg.exceptions.iter().map(|e| e.app.as_str());
        #[cfg(target_os = "macos")]
        let ids = ids.chain(self.cfg.function_keys.iter().map(|r| r.app.as_str()));
        let mut seen = HashSet::new();
        let app_names = ids
            .chain(self.cfg.ignored_apps.iter().map(String::as_str))
            .chain(self.cfg.hover_focus.ignored_apps.iter().map(String::as_str))
            .filter(|id| seen.insert(*id))
            .filter_map(|id| Some((id.to_owned(), sops.app_name(id)?)))
            .collect();
        let mac = cfg!(target_os = "macos");
        State {
            lang: self.state.lang,
            config: to_value(&self.cfg),
            conflicts: layout.chain(switcher).collect(),
            paused: self.state.paused,
            accessibility: mac.then_some(self.state.trusted),
            screen_capture: mac.then(|| ops.screen_capture_allowed()),
            login_item,
            version: env!("CARGO_PKG_VERSION").into(),
            config_path: self.config_path.display().to_string(),
            app_names,
            config_notice: self
                .unreadable
                .as_ref()
                .map(|reason| match &self.unreadable_backup {
                    Some(b) => self
                        .state
                        .lang
                        .unreadable_after(reason.get(self.state.lang), b.display()),
                    None => self
                        .state
                        .lang
                        .unreadable_before(reason.get(self.state.lang)),
                }),
            update: self.updater.status(),
            #[cfg(target_os = "macos")]
            function_key_notice: sops.function_key_notice(self.state.lang),
            hyper: if self.cfg.hyper.key.is_none() {
                tabtile_platform::HyperStatus::Off
            } else if !self.state.trusted {
                tabtile_platform::HyperStatus::NoAccessibility
            } else if self.state.paused {
                tabtile_platform::HyperStatus::Paused
            } else {
                sops.hyper_health()
            },
            displays: ops
                .displays()
                .into_iter()
                .map(|d| DisplayInfo {
                    primary: d.frame.x == 0 && d.frame.y == 0,
                    frame: d.frame,
                })
                .collect(),
        }
    }

    /// 向已连接的设置窗口发送当前状态。
    fn push_state(&self, ack: Option<u64>, ops: &impl SwitcherOps, sops: &impl SettingsOps) {
        if let Some(conn) = self.settings_conn {
            let state = self.state(ops, sops);
            let state = Box::new(state);
            self.bridge.send(conn, ServerMsg::State { ack, state });
        }
    }

    /// 打开设置窗口：已连接则置前；上次启动的设置进程还在启动中则什么也不做；否则启动设置进程。
    /// `page` 不为空时切到该页（启动中的设置窗口在连上后切换）；为空时保持设置窗口当前的页面。
    fn open_settings(
        &mut self,
        sops: &impl SettingsOps,
        page: Option<SettingsPage>,
    ) -> Result<OpenSettings, Localized<String>> {
        if let Some(conn) = self.settings_conn {
            self.bridge.send(conn, ServerMsg::Raise { page });
            log::info!("settings: raise");
            return Ok(OpenSettings::Raise);
        }
        if self
            .settings_pid
            .is_some_and(|pid| sops.settings_running(pid))
        {
            if page.is_some() {
                self.pending_page = page;
            }
            log::info!("settings: pending");
            return Ok(OpenSettings::Pending);
        }
        let endpoint = self
            .bridge
            .endpoint()
            .ok_or_else(|| Localized::render(|lang| i18n::NO_CHANNEL.text(lang).to_owned()))?;
        match sops.spawn_settings(endpoint, self.state.lang) {
            Ok(pid) => {
                log::info!("settings: spawn pid={pid}");
                self.settings_pid = Some(pid);
                self.pending_page = page;
                Ok(OpenSettings::Spawn)
            }
            Err(e) => {
                log::warn!("settings: spawn failed {}", e.zh);
                Err(e)
            }
        }
    }
}

/// 快捷键录制。
impl AppHandler {
    /// 更新策略；录制期间两类组合保持注销，结束录制后按当前配置恢复注册。
    fn resync_all(&mut self, host: &mut (impl HotkeyHost + SwitcherHost + SwitcherUi)) {
        let register = self.recording.is_none();
        if register {
            self.state.sync_hotkeys(&self.cfg, host);
        }
        self.apply_policy(host);
        if register && !self.state.switcher_enabled() {
            self.state.sync_switcher(&self.cfg, host);
        }
    }

    /// 全局绑定需要实际注册才能判断冲突。功能键只回填草稿，不受布局忽略名单影响。
    fn record_refusal(&self, target: RecordTarget) -> Option<&'static str> {
        if target.is_function() && self.cfg.hyper.key.is_some() {
            return Some(
                i18n::Label {
                    zh: "录入前请关闭 TabTile 的 Hyper Key。",
                    en: "Turn off TabTile Hyper Key before recording.",
                }
                .text(self.state.lang),
            );
        }
        if self.state.paused {
            Some(i18n::RESUME_TO_RECORD.text(self.state.lang))
        } else if !self.state.trusted || (!target.is_function() && !self.state.active(&self.cfg)) {
            Some(i18n::DISABLED_TO_RECORD.text(self.state.lang))
        } else {
            None
        }
    }

    /// 开始录制：会话打开时先取消，注销全部快捷键与切换器组合，再请平台抓取。已在录制时结束旧的、以新 token 继续。
    fn start_record(
        &mut self,
        conn: u64,
        seq: u64,
        target: RecordTarget,
        ops: &impl SwitcherOps,
        sops: &impl SettingsOps,
        host: &mut (impl HotkeyHost + SwitcherHost + SwitcherUi + MenuHost + RecordHost),
    ) {
        if let Some(reason) = self.record_refusal(target) {
            let outcome = RecordOutcome::Rejected {
                shortcut: None,
                reason: reason.into(),
            };
            self.reply_record(conn, seq, (outcome, None), ops, sops);
            return;
        }
        if self.recording.take().is_some() {
            host.end_recording();
        }
        self.switcher.cancel(host);
        host.unregister_all();
        host.set_switcher_hotkeys(&[]);
        self.record_token = self.record_token.wrapping_add(1);
        let token = self.record_token;
        let (started, log_target): (_, &dyn std::fmt::Debug) = match &target {
            RecordTarget::Binding(binding) => (host.begin_recording(token), binding),
            #[cfg(target_os = "macos")]
            RecordTarget::FunctionDraft => (host.begin_function_recording(token), &target),
        };
        match started {
            Ok(()) => {
                log::info!("ipc: record start target={log_target:?} token={token}");
                self.recording = Some(Recording {
                    conn,
                    token,
                    target,
                    seq,
                });
            }
            Err(e) => {
                self.restore_after_record(target, sops, host);
                let outcome = RecordOutcome::Rejected {
                    shortcut: None,
                    reason: self.state.lang.record_failed(&e.message(self.state.lang)),
                };
                self.reply_record(conn, seq, (outcome, None), ops, sops);
            }
        }
    }

    /// 录入期间可能在后台撤权，没有前台变化或状态查询。恢复注册前同步权限和菜单。
    fn restore_after_record(
        &mut self,
        target: RecordTarget,
        sops: &impl SettingsOps,
        host: &mut (impl HotkeyHost + SwitcherHost + SwitcherUi + MenuHost),
    ) {
        let revoked =
            target.is_function() && self.state.trusted && !sops.accessibility_trusted(false);
        if revoked {
            self.state.trusted = false;
        }
        self.resync_all(host);
        if revoked {
            host.set_menu(&self.menu());
        }
    }

    /// 结束进行中的录制并按当前权限恢复快捷键，返回被结束的录制。
    fn end_record(
        &mut self,
        sops: &impl SettingsOps,
        host: &mut (impl HotkeyHost + SwitcherHost + SwitcherUi + MenuHost + RecordHost),
    ) -> Option<Recording> {
        let r = self.recording.take()?;
        host.end_recording();
        self.restore_after_record(r.target, sops, host);
        Some(r)
    }

    /// 设置窗口请求取消（或在录制中改了别的设置）：结束录制并回 `Cancelled`。
    fn cancel_record_for_request(
        &mut self,
        ops: &impl SwitcherOps,
        sops: &impl SettingsOps,
        host: &mut (impl HotkeyHost + SwitcherHost + SwitcherUi + MenuHost + RecordHost),
    ) {
        if let Some(r) = self.end_record(sops, host) {
            log::info!("ipc: record cancelled reason=request");
            self.reply_record(r.conn, r.seq, (RecordOutcome::Cancelled, None), ops, sops);
        }
    }

    /// 平台送回录制结果：不是当前录制的丢弃；否则恢复快捷键，Esc 为取消，其余交给判定。
    /// 录制结果：`hyper` 为组合是按住 Hyper Key 得到的；切换器组合不接受这种组合（切换器靠修饰键状态识别，Hyper 发不出真实修饰键）。
    fn on_recorded(
        &mut self,
        token: u32,
        shortcut: Option<Output>,
        hyper: bool,
        ops: &impl SwitcherOps,
        sops: &impl SettingsOps,
        host: &mut (impl HotkeyHost + SwitcherHost + SwitcherUi + MenuHost + RecordHost),
    ) {
        if self.recording.as_ref().is_none_or(|r| r.token != token) {
            return;
        }
        let Some(r) = self.end_record(sops, host) else {
            return;
        };
        let result = match (r.target, shortcut) {
            (_, None) | (RecordTarget::Binding(_), Some(Output::Extended(..))) => {
                (RecordOutcome::Cancelled, None)
            }
            #[cfg(target_os = "macos")]
            (RecordTarget::FunctionDraft, Some(_)) if !self.state.trusted => {
                (RecordOutcome::Cancelled, None)
            }
            #[cfg(target_os = "macos")]
            (RecordTarget::FunctionDraft, Some(sc)) => (
                RecordOutcome::Captured {
                    shortcut: sc.to_string(),
                },
                None,
            ),
            (
                RecordTarget::Binding(
                    BindingTarget::SwitcherSet(_) | BindingTarget::NewSwitcherSet,
                ),
                Some(Output::Shortcut(sc)),
            ) if hyper => {
                let reason = i18n::HYPER_NOT_FOR_SWITCHER.text(self.state.lang).into();
                (
                    RecordOutcome::Rejected {
                        shortcut: Some(sc.to_string()),
                        reason,
                    },
                    None,
                )
            }
            (RecordTarget::Binding(target), Some(Output::Shortcut(sc))) => {
                self.judge(target, sc, ops, host)
            }
        };
        self.reply_record(r.conn, r.seq, result, ops, sops);
    }

    /// 录到（或预设）的组合能否绑给 `target`（顺序固定）：缺修饰键拒绝；与本程序其他绑定重复为冲突；
    /// 试用候选配置（不写文件），该目标注册失败则恢复原配置、记为冲突；否则写入文件。返回结果与保存失败的原因。
    fn judge(
        &mut self,
        target: BindingTarget,
        sc: tabtile_core::shortcut::Shortcut,
        ops: &impl SwitcherOps,
        host: &mut (impl HotkeyHost + SwitcherHost + SwitcherUi + MenuHost),
    ) -> (RecordOutcome, Option<String>) {
        let shortcut = sc.to_string();
        if !recordable(sc) {
            let reason = (if cfg!(windows) {
                i18n::WIN_MODIFIER
            } else {
                i18n::MAC_MODIFIER
            })
            .text(self.state.lang)
            .into();
            return (
                RecordOutcome::Rejected {
                    shortcut: Some(shortcut),
                    reason,
                },
                None,
            );
        }
        if let Some(owner) = binding_owner(&self.cfg, sc, target) {
            let reason = self
                .state
                .lang
                .duplicate(&target_name(&self.cfg, owner, self.state.lang));
            return (RecordOutcome::Conflict { shortcut, reason }, None);
        }
        let mut candidate = self.cfg.clone();
        let actual = match set_binding_localized(&mut candidate, target, Some(sc)) {
            Ok(t) => t,
            Err(e) => {
                let reason = e.text(self.state.lang).into();
                return (
                    RecordOutcome::Rejected {
                        shortcut: Some(shortcut),
                        reason,
                    },
                    None,
                );
            }
        };
        let old = self.cfg.clone();
        self.apply_config(candidate, false, ops, host);
        if let Some(reason) = self.conflict_reason(actual) {
            self.apply_config(old, false, ops, host);
            return (RecordOutcome::Conflict { shortcut, reason }, None);
        }
        let saved = self.save();
        (RecordOutcome::Saved { shortcut }, saved)
    }

    /// 目标在最近一次同步里未生效的原因。
    fn conflict_reason(&self, target: BindingTarget) -> Option<String> {
        let layout = self
            .state
            .conflicts
            .iter()
            .find(|c| BindingTarget::from(c.cmd) == target)
            .map(|c| c.reason.get(self.state.lang).clone());
        layout.or_else(|| match target {
            BindingTarget::SwitcherSet(i) => self
                .state
                .switcher_conflicts
                .iter()
                .find(|c| c.set == i)
                .map(|c| c.reason.get(self.state.lang).clone()),
            _ => None,
        })
    }

    /// 回报录制结果（保存失败时另回错误），再回带 `ack` 的状态。
    fn reply_record(
        &self,
        conn: u64,
        seq: u64,
        (outcome, save_error): (RecordOutcome, Option<String>),
        ops: &impl SwitcherOps,
        sops: &impl SettingsOps,
    ) {
        let (shortcut, reason) = match &outcome {
            #[cfg(target_os = "macos")]
            RecordOutcome::Captured { .. } => (None, ""),
            RecordOutcome::Saved { shortcut } => (Some(shortcut.as_str()), ""),
            RecordOutcome::Conflict { shortcut, reason } => {
                (Some(shortcut.as_str()), reason.as_str())
            }
            RecordOutcome::Rejected { shortcut, reason } => (shortcut.as_deref(), reason.as_str()),
            RecordOutcome::Cancelled => (None, ""),
        };
        let kind = match &outcome {
            #[cfg(target_os = "macos")]
            RecordOutcome::Captured { .. } => "captured",
            RecordOutcome::Saved { .. } => "saved",
            RecordOutcome::Conflict { .. } => "conflict",
            RecordOutcome::Rejected { .. } => "rejected",
            RecordOutcome::Cancelled => "cancelled",
        };
        log::info!(
            "ipc: record outcome={kind} shortcut={} reason={reason}",
            shortcut.unwrap_or("-")
        );
        self.bridge.send(conn, ServerMsg::Recorded { outcome });
        if let Some(e) = save_error {
            self.bridge.send(
                conn,
                ServerMsg::Error {
                    message: self.state.lang.save_failed(e),
                },
            );
        }
        self.push_state(Some(seq), ops, sops);
    }

    /// 前台应用变化。录制中切到设置进程以外的应用时：先结束录制，再更新前台与授权，最后完整重新同步并回 `Cancelled`；
    /// 录制中切到设置进程自己时只记下前台，不重新注册。返回是否需要刷新菜单。
    fn on_foreground(
        &mut self,
        app: String,
        trusted: bool,
        ops: &impl SwitcherOps,
        sops: &impl SettingsOps,
        host: &mut (impl HotkeyHost + SwitcherHost + SwitcherUi + MenuHost + RecordHost),
    ) -> bool {
        if self.recording.is_none() {
            return self.foreground_app(app, trusted, ops, host);
        }
        if (trusted || !self.function_recording())
            && SETTINGS_APPS.iter().any(|s| app.eq_ignore_ascii_case(s))
        {
            self.switcher.on_foreground_app(&app, ops);
            self.state.foreground_app = app;
            self.state.trusted = trusted;
            return false;
        }
        let r = self.recording.take().expect("上面已判断有录制");
        host.end_recording();
        log::info!("ipc: record cancelled reason=focus");
        self.switcher.on_foreground_app(&app, ops);
        self.state.foreground_app = app;
        self.state.trusted = trusted;
        self.resync_all(host);
        self.reply_record(r.conn, r.seq, (RecordOutcome::Cancelled, None), ops, sops);
        true
    }
}

/// 平台的应用条目转为消息里的形式。
fn app_info(a: tabtile_platform::AppEntry) -> AppInfo {
    AppInfo {
        name: a.name,
        id: a.id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::{
        FakeHost, FakeOps, FakeSwitcherOps, FakeUi, default_binding_count, screen, win,
    };
    use crate::state::hotkey_id;
    use tabtile_core::action::{Action, Command};
    use tabtile_platform::{HotkeyError, MenuItem, Rect};

    const W: Rect = Rect {
        x: 0,
        y: 0,
        w: 1000,
        h: 800,
    };

    fn handler(ignored: &[&str]) -> AppHandler {
        let cfg = Config {
            ignored_apps: ignored.iter().map(|s| (*s).to_owned()).collect(),
            language: Language::ZhHans,
            ..Config::default()
        };
        AppHandler::new(
            cfg,
            std::env::temp_dir().join("tabtile-unused-config.json"),
            std::env::temp_dir(),
            crate::bridge::Bridge::detached(None),
            false,
        )
    }

    use super::ipc_tests::Rig;

    /// 每个平台需要自动引导的启动条件。测试显式指定语言。
    fn welcome_rig(name: &str, first_run: bool, trusted: bool) -> Rig {
        let r = Rig::before_start(
            name,
            Config {
                language: Language::ZhHans,
                ..Config::default()
            },
            first_run,
        );
        r.sops.untrusted.set(!trusted);
        r
    }

    /// 模拟平台投递 Started 以及同一事件的菜单更新出口。
    fn boot(r: &mut Rig) {
        r.h.on_started(&r.ops, &r.sops, &mut r.host);
        r.h.finish_event(true, &r.ops, &r.sops, &mut r.host);
    }

    /// 未切换前台时通过 GetState 感知授权；重复查询只回状态。
    #[test]
    fn trust_change_seen_on_get_state() {
        let mut r = welcome_rig("get-state-trust", false, false);
        boot(&mut r);
        r.hello(1, Role::Settings);
        r.sent();
        let needs_permission = |items: &[MenuItem]| {
            items.iter().any(|item|
            matches!(item, MenuItem::Command { label, .. } if label == i18n::AX_REQUIRED.zh))
        };
        assert!(needs_permission(r.host.menus.last().unwrap()));
        assert!(r.host.registered.is_empty());
        r.sops.untrusted.set(false);
        r.send(1, ClientMsg::GetState);
        assert_eq!(r.host.registered.len(), default_binding_count());
        assert!(r.host.policies.last().unwrap().enabled);
        assert!(!r.host.switcher_triggers.is_empty());
        assert!(r.host.drag_policies.last().unwrap().is_some());
        assert!(!needs_permission(r.host.menus.last().unwrap()));
        let reply = r.sent();
        let [(1, ServerMsg::State { ack: None, state })] = reply.as_slice() else {
            panic!("状态回包 {reply:?}")
        };
        assert_eq!(
            state.accessibility,
            cfg!(target_os = "macos").then_some(true)
        );
        let counts = (
            r.host.unregister_calls,
            r.host.switcher_sets,
            r.host.policies.len(),
            r.host.menus.len(),
        );
        r.send(1, ClientMsg::GetState);
        assert!(matches!(
            r.sent().as_slice(),
            [(1, ServerMsg::State { ack: None, .. })]
        ));
        assert_eq!(
            counts,
            (
                r.host.unregister_calls,
                r.host.switcher_sets,
                r.host.policies.len(),
                r.host.menus.len()
            )
        );
        assert_eq!(*r.sops.trust_queries.borrow(), [true, false, false]);
    }

    /// 录制用户的按键时，轮询的授权变化更新策略，但不会提前恢复拦截或取消录制。
    #[test]
    fn trust_poll_preserves_recording() {
        let mut r = welcome_rig("record-trust", false, true);
        boot(&mut r);
        r.hello(1, Role::Settings);
        r.send(
            1,
            ClientMsg::Record {
                seq: 1,
                target: BindingTarget::Action(Action::LeftHalf),
            },
        );
        let token = r.h.recording.as_ref().unwrap().token;
        for trusted in [false, true] {
            r.sops.untrusted.set(!trusted);
            r.send(1, ClientMsg::GetState);
            assert_eq!(r.h.recording.as_ref().unwrap().token, token);
            assert_eq!(r.host.policies.last().unwrap().enabled, trusted);
            assert_eq!(r.host.drag_policies.last().unwrap().is_some(), trusted);
            assert!(r.host.registered.is_empty() && r.host.switcher_triggers.is_empty());
        }
        r.send(1, ClientMsg::CancelRecord);
        assert_eq!(r.host.registered.len(), default_binding_count());
        assert!(!r.host.switcher_triggers.is_empty());
    }

    /// 已有配置的 Mac 在辅助功能授权丢失时也打开引导。
    #[cfg(target_os = "macos")]
    #[test]
    fn untrusted_start_opens_welcome() {
        let mut r = welcome_rig("untrusted-start", false, false);
        boot(&mut r);
        assert_eq!(*r.sops.spawned.borrow(), ["ep-test"]);
        assert_eq!(r.h.pending_page, Some(SettingsPage::Welcome));
    }

    /// 已授权 Mac 首次安装也无需引导；Windows 已有配置时无需欢迎页。
    #[test]
    fn trusted_start_opens_nothing() {
        let mut r = welcome_rig("trusted-start", cfg!(target_os = "macos"), true);
        boot(&mut r);
        assert!(r.sops.spawned.borrow().is_empty());
        assert!(r.h.pending_page.is_none());
    }

    /// Windows 首次启动自动打开欢迎页。
    #[cfg(windows)]
    #[test]
    fn first_run_opens_welcome() {
        let mut r = welcome_rig("first-run", true, true);
        boot(&mut r);
        assert_eq!(*r.sops.spawned.borrow(), ["ep-test"]);
        assert_eq!(r.h.pending_page, Some(SettingsPage::Welcome));
    }

    /// 前台或权限轮询不再自动唤起已关闭的引导。
    #[test]
    fn welcome_opens_once_per_run() {
        let mut r = welcome_rig("once", true, cfg!(windows));
        boot(&mut r);
        r.hello(1, Role::Settings);
        r.sent();
        r.send(1, ClientMsg::GetState);
        assert!(
            !r.sent()
                .iter()
                .any(|(_, m)| matches!(m, ServerMsg::Raise { .. }))
        );
        r.h.on_disconnect(1, &r.sops, &mut r.host);
        r.sops.running.set(false);
        r.h.on_foreground(
            "example".into(),
            cfg!(windows),
            &r.ops,
            &r.sops,
            &mut r.host,
        );
        assert_eq!(r.sops.spawned.borrow().len(), 1);
    }

    /// 启动时已有设置连接，复用窗口。
    #[test]
    fn welcome_raises_when_settings_connected() {
        let mut r = welcome_rig("connected-welcome", true, cfg!(windows));
        r.hello(1, Role::Settings);
        r.sent();
        boot(&mut r);
        assert!(r.sops.spawned.borrow().is_empty());
        assert!(r.sent().contains(&(
            1,
            ServerMsg::Raise {
                page: Some(SettingsPage::Welcome)
            }
        )));
    }

    /// 普通设置已在启动时，先回握手和状态，再对同一进程指定引导页。
    #[test]
    fn welcome_waits_for_handshake() {
        let mut r = welcome_rig("pending-welcome", true, cfg!(windows));
        assert_eq!(r.h.open_settings(&r.sops, None), Ok(OpenSettings::Spawn));
        boot(&mut r);
        assert!(r.sent().is_empty());
        r.hello(2, Role::Settings);
        assert!(matches!(
            r.sent().as_slice(),
            [
                (2, ServerMsg::Hello { .. }),
                (2, ServerMsg::State { .. }),
                (
                    2,
                    ServerMsg::Raise {
                        page: Some(SettingsPage::Welcome)
                    }
                )
            ]
        ));
        assert_eq!(r.sops.spawned.borrow().len(), 1);
    }

    /// “稍后”断开连接后手动打开，新的设置进程进入默认页面。
    #[test]
    fn manual_open_after_later_is_normal_page() {
        let mut r = welcome_rig("later-open", true, cfg!(windows));
        boot(&mut r);
        r.hello(1, Role::Settings);
        assert!(r.sent().contains(&(
            1,
            ServerMsg::Raise {
                page: Some(SettingsPage::Welcome)
            }
        )));
        r.h.on_disconnect(1, &r.sops, &mut r.host);
        r.sops.running.set(false);
        assert_eq!(r.h.open_settings(&r.sops, None), Ok(OpenSettings::Spawn));
        r.hello(2, Role::Settings);
        assert!(matches!(
            r.sent().as_slice(),
            [(2, ServerMsg::Hello { .. }), (2, ServerMsg::State { .. })]
        ));
    }

    #[test]
    fn startup_with_ignored_app_registers_nothing() {
        let mut h = handler(&["notepad.exe"]);
        let mut host = FakeHost::default();
        h.foreground_app(
            "Notepad.exe".into(),
            true,
            &crate::fakes::FakeSwitcherOps::new(vec![]),
            &mut host,
        );
        h.started(true, &FakeSwitcherOps::new(vec![]), &mut host);
        assert_eq!((host.registered.len(), h.state.registered), (0, 0));
    }

    #[test]
    fn ignored_app_unregisters_and_resumes() {
        let mut h = handler(&["notepad.exe"]);
        let mut host = FakeHost::default();
        h.started(true, &FakeSwitcherOps::new(vec![]), &mut host);
        assert_eq!(host.registered.len(), default_binding_count());
        assert!(h.foreground_app(
            "notepad.exe".into(),
            true,
            &crate::fakes::FakeSwitcherOps::new(vec![]),
            &mut host
        ));
        assert_eq!(host.registered.len(), 0);
        assert!(h.foreground_app(
            "explorer.exe".into(),
            true,
            &crate::fakes::FakeSwitcherOps::new(vec![]),
            &mut host
        ));
        assert_eq!(host.registered.len(), default_binding_count());
        assert!(!h.foreground_app(
            "cmd.exe".into(),
            true,
            &crate::fakes::FakeSwitcherOps::new(vec![]),
            &mut host
        ));
    }

    #[test]
    fn layout_change_resyncs_conflicts() {
        let mut h = handler(&[]);
        let mut host = FakeHost::default();
        h.started(true, &FakeSwitcherOps::new(vec![]), &mut host);
        host.fail = vec![(
            hotkey_id(Command::Action(Action::LeftHalf)),
            HotkeyError::Occupied,
        )];
        h.resync(&mut host);
        assert!(
            h.state
                .conflicts
                .iter()
                .any(|c| c.cmd == Command::Action(Action::LeftHalf))
        );
        assert_eq!(h.state.registered, default_binding_count() - 1);
        assert!(h.menu().iter().any(
            |i| matches!(i, MenuItem::Submenu { label, .. } if label == "未生效的快捷键（1）")
        ));
    }

    #[test]
    fn untrusted_registers_nothing_until_granted() {
        let mut h = handler(&[]);
        let mut host = FakeHost::default();
        h.started(false, &FakeSwitcherOps::new(vec![]), &mut host);
        assert_eq!((host.registered.len(), h.state.registered), (0, 0));
        assert!(h.foreground_app(
            "com.apple.finder".into(),
            true,
            &crate::fakes::FakeSwitcherOps::new(vec![]),
            &mut host
        ));
        assert_eq!(host.registered.len(), default_binding_count());
    }

    #[test]
    fn hotkey_ignored_when_inactive() {
        let mut h = handler(&["notepad.exe"]);
        let mut host = FakeHost::default();
        h.started(true, &FakeSwitcherOps::new(vec![]), &mut host);
        h.foreground_app(
            "notepad.exe".into(),
            true,
            &crate::fakes::FakeSwitcherOps::new(vec![]),
            &mut host,
        );
        let ops = FakeOps::new(
            vec![win(Rect {
                x: 100,
                y: 100,
                w: 400,
                h: 300,
            })],
            vec![vec![screen(W)]],
        );
        assert_eq!(
            h.hotkey(&ops, Some(()), hotkey_id(Command::Action(Action::LeftHalf))),
            None
        );
        assert!(
            ops.calls.borrow().is_empty(),
            "未启用时到达的热键不执行动作：{:?}",
            ops.calls.borrow()
        );
    }

    #[test]
    fn no_focused_window_does_nothing() {
        let ops = FakeOps::new(vec![], vec![]);
        assert_eq!(handler(&[]).on_hotkey(&ops, None, 1), None);
        assert!(ops.calls.borrow().is_empty());
    }

    #[test]
    fn focus_change_resets_repeat() {
        let half = Rect {
            x: 0,
            y: 0,
            w: 500,
            h: 800,
        };
        let ops = FakeOps::new(
            vec![
                win(Rect {
                    x: 100,
                    y: 100,
                    w: 400,
                    h: 300,
                }),
                win(half),
            ],
            vec![vec![screen(W)]],
        );
        let mut h = handler(&[]);
        let id = hotkey_id(Command::Action(Action::LeftHalf));
        h.on_hotkey(&ops, Some(()), id);
        let mut ui = FakeUi::default();
        h.focus_changed(Some(8), &mut ui);
        h.focus_changed(Some(7), &mut ui);
        h.on_hotkey(&ops, Some(()), id);
        assert_eq!(ops.calls.borrow().last().unwrap(), "set_frame(0,0,500,800)");
    }

    #[test]
    fn policy_follows_pause_and_trust() {
        let sops = crate::fakes::FakeSettingsOps::default();
        let ops = FakeSwitcherOps::new(vec![]);
        let mut h = handler(&[]);
        let mut host = FakeHost::default();
        let enabled = |host: &FakeHost| host.policies.last().map(|p| p.enabled);
        h.started(true, &ops, &mut host);
        assert_eq!(enabled(&host), Some(true));
        h.toggle_pause(&ops, &sops, &mut host);
        assert_eq!(enabled(&host), Some(false));
        h.toggle_pause(&ops, &sops, &mut host);
        assert_eq!(enabled(&host), Some(true));
        h.foreground_app(
            "com.apple.finder".into(),
            false,
            &crate::fakes::FakeSwitcherOps::new(vec![]),
            &mut host,
        );
        assert_eq!(enabled(&host), Some(false));
    }

    /// 状态里的应用显示名覆盖三张名单：切换例外、布局忽略与悬停聚焦忽略。
    #[test]
    fn state_names_cover_hover_ignored() {
        let mut h = handler(&["com.example.layout"]);
        h.cfg.hover_focus.ignored_apps = vec!["com.example.hover".into()];
        let mut sops = crate::fakes::FakeSettingsOps::default();
        for id in ["com.example.layout", "com.example.hover"] {
            sops.names.insert(id.into(), format!("{id} 名称"));
        }
        let state = h.state(&FakeSwitcherOps::new(vec![]), &sops);
        assert_eq!(
            state.app_names.get("com.example.hover").map(String::as_str),
            Some("com.example.hover 名称")
        );
        assert!(state.app_names.contains_key("com.example.layout"));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn function_keys_follow_pause_trust_and_hyper() {
        let sops = crate::fakes::FakeSettingsOps::default();
        let ops = FakeSwitcherOps::new(vec![]);
        let mut h = handler(&[]);
        let mut host = FakeHost::default();
        h.started(true, &ops, &mut host);
        assert!(host.function_keys.is_empty());
        let mut cfg = h.cfg.clone();
        cfg.function_keys
            .push(tabtile_core::function_keys::Rule::new("example", "f7", "").unwrap());
        h.apply_config(cfg.clone(), false, &ops, &mut host);
        assert_eq!(host.function_keys, cfg.function_keys);
        h.toggle_pause(&ops, &sops, &mut host);
        assert!(host.function_keys.is_empty());
        h.toggle_pause(&ops, &sops, &mut host);
        assert_eq!(host.function_keys, cfg.function_keys);
        cfg.hyper.key = Some(tabtile_core::hyper::HyperKey::CapsLock);
        h.apply_config(cfg.clone(), false, &ops, &mut host);
        assert!(host.function_keys.is_empty());
        cfg.hyper.key = None;
        h.apply_config(cfg, false, &ops, &mut host);
        assert_eq!(host.function_keys.len(), 1);
        h.foreground_app("other".into(), false, &ops, &mut host);
        assert!(host.function_keys.is_empty());
    }

    /// 悬停聚焦策略：配置开启、已授权且未暂停时下发配置里的设置，否则下发 None；改配置后重新下发。
    #[test]
    fn hover_policy_follows_config_pause_and_trust() {
        let sops = crate::fakes::FakeSettingsOps::default();
        let ops = FakeSwitcherOps::new(vec![]);
        let mut h = handler(&[]);
        let mut host = FakeHost::default();
        h.started(true, &ops, &mut host);
        assert_eq!(host.hover_policies.last(), Some(&None));
        let mut cfg = h.cfg.clone();
        cfg.hover_focus = tabtile_core::hover_focus::HoverFocusSettings {
            enabled: true,
            ignored_apps: vec!["com.example.x".into()],
            ..Default::default()
        };
        h.apply_config(cfg.clone(), false, &ops, &mut host);
        assert_eq!(
            host.hover_policies.last(),
            Some(&Some(cfg.hover_focus.clone()))
        );
        h.toggle_pause(&ops, &sops, &mut host);
        assert_eq!(host.hover_policies.last(), Some(&None));
        h.toggle_pause(&ops, &sops, &mut host);
        assert_eq!(
            host.hover_policies.last(),
            Some(&Some(cfg.hover_focus.clone()))
        );
        h.foreground_app("com.apple.finder".into(), false, &ops, &mut host);
        assert_eq!(host.hover_policies.last(), Some(&None));
    }

    #[test]
    fn drag_policy_follows_config_pause_and_trust() {
        let sops = crate::fakes::FakeSettingsOps::default();
        let ops = FakeSwitcherOps::new(vec![]);
        let mut h = handler(&["com.example.ignored"]);
        let mut host = FakeHost::default();
        h.started(true, &ops, &mut host);
        let want = tabtile_core::drag::default_drag(cfg!(windows));
        assert_eq!(
            host.drag_policies.last(),
            Some(&Some(tabtile_platform::DragPolicy {
                move_mods: want.move_mods,
                resize_mods: want.resize_mods,
                ignored_apps: vec!["com.example.ignored".into()],
            }))
        );
        h.toggle_pause(&ops, &sops, &mut host);
        assert_eq!(host.drag_policies.last(), Some(&None));
        h.toggle_pause(&ops, &sops, &mut host);
        assert!(matches!(host.drag_policies.last(), Some(Some(_))));
        h.foreground_app(
            "com.apple.finder".into(),
            false,
            &crate::fakes::FakeSwitcherOps::new(vec![]),
            &mut host,
        );
        assert_eq!(host.drag_policies.last(), Some(&None));
        // 配置里关闭了鼠标拖动：已授权、未暂停也不启用。
        let mut cfg = Config {
            language: Language::ZhHans,
            ..Config::default()
        };
        cfg.mouse_drag.enabled = false;
        let mut off = AppHandler::new(
            cfg,
            std::env::temp_dir().join("tabtile-unused-config.json"),
            std::env::temp_dir(),
            crate::bridge::Bridge::detached(None),
            false,
        );
        let mut host = FakeHost::default();
        off.started(true, &ops, &mut host);
        assert_eq!(host.drag_policies.last(), Some(&None));
    }

    /// 切换器的组合与显示器快捷键重复时，切换器那一套记为冲突。
    #[test]
    fn switcher_conflict_with_display_shortcut() {
        let cfg = Config {
            language: Language::ZhHans,
            display_shortcuts: vec![Some("cmd+tab".parse().unwrap())],
            ..Config::default()
        };
        let mut h = AppHandler::new(
            cfg,
            std::env::temp_dir().join("tabtile-unused-config.json"),
            std::env::temp_dir(),
            crate::bridge::Bridge::detached(None),
            false,
        );
        let mut host = FakeHost::default();
        h.started(true, &FakeSwitcherOps::new(vec![]), &mut host);
        let c = h
            .state
            .switcher_conflicts
            .iter()
            .find(|c| c.set == 0)
            .expect("第一套冲突");
        assert_eq!(c.reason.zh, "与「移到第 1 块显示器」重复");
    }

    /// 发给设置程序的状态带显示器列表（顺序即编号），主屏是左上角为 (0, 0) 的那块。
    #[test]
    fn state_includes_displays() {
        let h = handler(&[]);
        let ops = FakeSwitcherOps::new(vec![]);
        *ops.displays.borrow_mut() = vec![
            crate::fakes::display(0, 1920),
            crate::fakes::display(1920, 1280),
        ];
        let state = h.state(&ops, &crate::fakes::FakeSettingsOps::default());
        assert_eq!(state.displays.len(), 2);
        assert!(state.displays[0].primary);
        assert!(!state.displays[1].primary);
        assert_eq!(state.displays[1].frame.x, 1920);
    }

    #[test]
    fn switcher_conflict_with_layout_shortcut() {
        let mut cfg = Config {
            language: Language::ZhHans,
            ..Config::default()
        };
        cfg.bindings
            .insert(Action::LeftHalf, Some("cmd+tab".parse().unwrap()));
        let mut h = AppHandler::new(
            cfg,
            std::env::temp_dir().join("tabtile-unused-config.json"),
            std::env::temp_dir(),
            crate::bridge::Bridge::detached(None),
            false,
        );
        let mut host = FakeHost::default();
        h.started(true, &FakeSwitcherOps::new(vec![]), &mut host);
        let c = h
            .state
            .switcher_conflicts
            .iter()
            .find(|c| c.set == 0)
            .expect("第一套冲突");
        assert_eq!(c.reason.zh, "与「左半」重复");
        assert!(host.switcher_triggers.iter().all(|t| t.set != 0));
        assert!(
            host.switcher_triggers
                .iter()
                .any(|t| t.set == 1 && !t.reverse)
        );
        let menu = h.menu();
        let sub = menu
            .iter()
            .find_map(|i| match i {
                MenuItem::Submenu { label, items } if label.starts_with("未生效的快捷键") => {
                    Some(items.clone())
                }
                _ => None,
            })
            .expect("未生效的快捷键");
        assert!(sub.iter().any(|i| matches!(
            i,
            MenuItem::Command { label, .. }
                if label.starts_with("切换器第一套") && label.contains("与「左半」重复")
        )));
    }

    #[test]
    fn layout_hotkeys_unaffected_by_switcher() {
        use crate::fakes::{FakeSwitcherOps, FakeUi};
        use tabtile_core::custom::{CustomSize, Position, TargetDisplay};
        let cfg = Config {
            custom_sizes: (0..1001)
                .map(|i| CustomSize {
                    name: format!("c{i}"),
                    shortcut: None,
                    position: Position::Left,
                    width: Some(400.0),
                    height: Some(300.0),
                    display: TargetDisplay::Same,
                })
                .collect(),
            language: Language::ZhHans,
            ..Config::default()
        };
        let mut h = AppHandler::new(
            cfg,
            std::env::temp_dir().join("tabtile-unused-config.json"),
            std::env::temp_dir(),
            crate::bridge::Bridge::detached(None),
            false,
        );
        let ops = FakeOps::new(
            vec![win(Rect {
                x: 100,
                y: 100,
                w: 500,
                h: 500,
            })],
            vec![vec![screen(W)]],
        );
        h.on_hotkey(&ops, Some(()), 1000 + 1000);
        assert!(
            ops.wrote(),
            "第 1001 条自定义尺寸照常执行：{:?}",
            ops.calls.borrow()
        );
        let before = ops.calls.borrow().len();
        let sw = FakeSwitcherOps::new(vec![]);
        let mut ui = FakeUi::default();
        let rest = h.switcher_event(
            Event::SwitcherOpen {
                set: 0,
                reverse: false,
                at_ms: 0,
            },
            0,
            &sw,
            &mut ui,
        );
        assert!(rest.is_none(), "切换器事件由控制器处理");
        assert_eq!(ops.calls.borrow().len(), before, "切换器事件不进入布局命令");
        assert!(ui.calls.contains(&"end".to_owned()));
    }

    #[test]
    fn quit_confirm_uses_key_time() {
        // 两次 Q 实际相隔 1601ms（超过确认时限），即使主线程排队后连在一起处理，也不能退出应用。
        use crate::fakes::{FakeSwitcherOps, FakeUi};
        use tabtile_core::switcher::{ActionKey, NavKey, Snapshot, WindowRecord};
        let w = |key: u64| WindowRecord {
            key,
            pid: key as u32,
            app: format!("a{key}"),
            app_name: "A".into(),
            icon_path: String::new(),
            title: String::new(),
            minimized: false,
            fullscreen: false,
            app_hidden: false,
            on_current_desktop: Some(true),
            display: Some(0),
            size: (0, 0),
        };
        let ops = FakeSwitcherOps::new(vec![Snapshot {
            windows: vec![w(1), w(2)],
            ..Default::default()
        }]);
        let mut ui = FakeUi::default();
        let mut h = handler(&[]);
        let q = |at_ms| Event::SessionKey {
            key: NavKey::Action(ActionKey::Quit),
            repeat: false,
            at_ms,
        };
        h.switcher_event(
            Event::SwitcherOpen {
                set: 0,
                reverse: false,
                at_ms: 0,
            },
            0,
            &ops,
            &mut ui,
        );
        h.switcher_event(q(10), 10, &ops, &mut ui);
        h.switcher_event(q(1611), 1611, &ops, &mut ui);
        assert!(ops.calls().is_empty(), "{:?}", ops.calls());
        h.switcher_event(q(1700), 1700, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["perform(Quit,Window(2))"]);
    }

    #[test]
    fn enabling_resyncs_switcher_hotkeys() {
        // 停用时平台不实际注册；变为启用后重新设置组合，拿到实际注册结果（冲突进菜单）。
        let mut h = handler(&[]);
        let mut host = FakeHost::default();
        h.started(false, &FakeSwitcherOps::new(vec![]), &mut host);
        let before = host.switcher_sets;
        h.foreground_app(
            "com.apple.finder".into(),
            true,
            &crate::fakes::FakeSwitcherOps::new(vec![]),
            &mut host,
        );
        assert_eq!(host.switcher_sets, before + 1);
    }

    #[test]
    fn layout_change_resyncs_switcher_hotkeys() {
        // 布局变化可能新增或去掉 AltGr 冲突：切换器组合也要重新设置并更新菜单。
        let mut h = handler(&[]);
        let mut host = FakeHost::default();
        h.started(true, &FakeSwitcherOps::new(vec![]), &mut host);
        let before = host.switcher_sets;
        h.layout_changed(&mut host);
        assert_eq!(host.switcher_sets, before + 1);
    }

    /// 第一套为 `style` 的处理者。
    fn styled(style: tabtile_core::switcher::Style) -> AppHandler {
        let mut cfg = Config {
            language: Language::ZhHans,
            ..Config::default()
        };
        cfg.switcher.sets[0].style = style;
        AppHandler::new(
            cfg,
            std::env::temp_dir().join("tabtile-unused-config.json"),
            std::env::temp_dir(),
            crate::bridge::Bridge::detached(None),
            false,
        )
    }

    #[test]
    fn started_prefetches_icons() {
        // 常驻程序启动后在后台先取一次图标，第一次打开切换器时不必先画占位文字。
        use tabtile_core::switcher::{Snapshot, WindowRecord};
        let mut h = styled(tabtile_core::switcher::Style::Icons);
        let mut host = FakeHost::default();
        let ops = FakeSwitcherOps::new(vec![Snapshot {
            windows: vec![WindowRecord {
                key: 1,
                pid: 10,
                app: "a".into(),
                app_name: "A".into(),
                icon_path: "/a".into(),
                title: String::new(),
                minimized: false,
                fullscreen: false,
                app_hidden: false,
                on_current_desktop: Some(true),
                display: Some(0),
                size: (0, 0),
            }],
            ..Default::default()
        }]);
        h.started(true, &ops, &mut host);
        assert_eq!(ops.icon_requests(), vec![vec!["a"]]);
    }

    #[test]
    fn started_requests_capture_only_for_thumbnails() {
        use tabtile_core::switcher::Style;
        for (style, allowed, want) in [
            (Style::Thumbnails, false, vec!["request_screen_capture"]),
            (Style::Thumbnails, true, vec!["prewarm_thumbnails"]),
            (Style::Icons, false, vec![]),
            (Style::Icons, true, vec![]),
        ] {
            let mut h = styled(style);
            let mut host = FakeHost::default();
            let ops = FakeSwitcherOps::new(vec![]);
            ops.capture_allowed.set(allowed);
            h.started(true, &ops, &mut host);
            assert_eq!(host.capture_calls, want, "{style:?} allowed={allowed}");
        }
    }

    /// 与 `handle` 对切换器事件的处理相同：交给控制器，再走统一出口。
    fn send(h: &mut AppHandler, e: Event, ops: &FakeSwitcherOps, host: &mut FakeHost) {
        if let Some(e) = h.switcher_event(e, 0, ops, host) {
            panic!("不是切换器事件：{e:?}");
        }
        h.sync_menu(false, ops, host);
    }

    #[test]
    fn capture_access_refreshes_menu_via_handler() {
        use tabtile_core::switcher::{NavKey, Style};
        crate::fakes::capture_logs();
        let notes = || {
            crate::fakes::logged()
                .iter()
                .filter(|l| l.as_str() == "switcher: 缩略图需要屏幕录制权限，按图标显示")
                .count()
        };
        let noticed = |host: &FakeHost| {
            host.menus.last().is_some_and(|m| {
                m.iter().any(|i| {
                    matches!(i, MenuItem::Command { label, .. } if label.starts_with("缩略图需要屏幕录制权限"))
                })
            })
        };
        let open = || Event::SwitcherOpen {
            set: 0,
            reverse: false,
            at_ms: 0,
        };
        let esc = || Event::SessionKey {
            key: NavKey::Escape,
            repeat: false,
            at_ms: 1,
        };
        let access = |session: u64, granted: bool| Event::CaptureAccess { session, granted };
        let mut h = styled(Style::Thumbnails);
        let mut host = FakeHost::default();
        let ops = FakeSwitcherOps::new(vec![crate::fakes::three_windows()]);
        // 会话 1 打开又关闭；会话 2 期间得知拒绝。
        send(&mut h, open(), &ops, &mut host);
        send(&mut h, esc(), &ops, &mut host);
        send(&mut h, open(), &ops, &mut host);
        let menus = host.menus.len();
        send(&mut h, access(2, false), &ops, &mut host);
        assert_eq!(host.menus.len(), menus + 1);
        assert!(noticed(&host));
        assert_eq!(notes(), 1);
        // 旧会话的结果不影响菜单。
        send(&mut h, access(1, true), &ops, &mut host);
        send(&mut h, access(1, false), &ops, &mut host);
        assert_eq!(host.menus.len(), menus + 1);
        // 会话 3 得知授权。
        send(&mut h, esc(), &ops, &mut host);
        send(&mut h, open(), &ops, &mut host);
        let menus = host.menus.len();
        send(&mut h, access(3, true), &ops, &mut host);
        assert_eq!(host.menus.len(), menus + 1);
        assert!(!noticed(&host));
        // 撤权后打开会话 4：开场拒绝，不会有 CaptureAccess。
        send(&mut h, esc(), &ops, &mut host);
        ops.capture_allowed.set(false);
        let menus = host.menus.len();
        send(&mut h, open(), &ops, &mut host);
        assert_eq!(host.menus.len(), menus + 1);
        assert!(noticed(&host));
    }
}

/// 设置窗口经 IPC 提交配置、即时生效与打开设置。
#[cfg(test)]
mod ipc_tests {
    use std::path::{Path, PathBuf};

    use tabtile_core::action::{Action, Command};
    use tabtile_core::config::{Config, to_json_string, to_value};
    use tabtile_ipc::{ClientMsg, PROTOCOL, Role, ServerMsg};
    use tabtile_platform::{HotkeyError, MenuItem};

    use super::*;
    use crate::bridge::{Bridge, Inbound};
    use crate::fakes::{FakeHost, FakeSettingsOps, FakeSwitcherOps, capture_logs, logged};
    use crate::menu::MENU_SETTINGS;

    /// 每个用例自己的临时目录。
    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tabtile-app-ipc-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    pub(super) struct Rig {
        pub(super) h: AppHandler,
        pub(super) ops: FakeSwitcherOps,
        pub(super) sops: FakeSettingsOps,
        pub(super) host: FakeHost,
        dir: PathBuf,
    }

    impl Rig {
        fn new(name: &str, cfg: Config) -> Rig {
            let mut rig = Self::before_start(name, cfg, false);
            rig.h.started(true, &rig.ops, &mut rig.host);
            rig
        }

        /// 构造尚未收到 Started 的真实事件处理器，供测试安排提前到达的 IPC 消息。
        pub(super) fn before_start(name: &str, cfg: Config, first_run: bool) -> Rig {
            let dir = tmp(name);
            let h = AppHandler::new(
                cfg,
                dir.join("config.json"),
                dir.join("logs"),
                Bridge::detached(Some("ep-test".into())),
                first_run,
            );
            Rig {
                h,
                ops: FakeSwitcherOps::new(vec![crate::fakes::three_windows()]),
                sops: FakeSettingsOps::default(),
                host: FakeHost::default(),
                dir,
            }
        }

        pub(super) fn send(&mut self, conn: u64, msg: ClientMsg) {
            self.h
                .on_client(conn, msg, &self.ops, &self.sops, &mut self.host);
        }

        pub(super) fn hello(&mut self, conn: u64, role: Role) {
            self.send(
                conn,
                ClientMsg::Hello {
                    protocol: PROTOCOL,
                    role,
                },
            );
        }

        pub(super) fn sent(&self) -> Vec<(u64, ServerMsg)> {
            self.h.bridge.take_sent()
        }

        fn path(&self) -> PathBuf {
            self.dir.join("config.json")
        }

        /// 与 `handle` 相同的两级分派：先交检查新版本（时间固定为 `UPDATE_NOW`），未消费的再交切换器
        /// （处理时刻为 0），再走统一出口。
        fn event(&mut self, e: Event) {
            self.event_at(e, 0);
        }

        /// 同 `event`，通知、重新打开与切换器使用指定的单调毫秒时刻 `now_ms`。
        fn event_at(&mut self, e: Event, now_ms: u64) {
            let mut refresh = false;
            let rest = self
                .h
                .update_event(
                    e,
                    UPDATE_NOW,
                    now_ms,
                    &self.sops,
                    &mut self.host,
                    &mut refresh,
                )
                .and_then(|e| self.h.switcher_event(e, now_ms, &self.ops, &mut self.host));
            if let Some(e) = rest {
                panic!("不是检查新版本或切换器的事件：{e:?}");
            }
            self.h
                .finish_event(refresh, &self.ops, &self.sops, &mut self.host);
        }

        /// 换上整份新配置（不写文件）。
        fn apply(&mut self, cfg: Config) {
            self.h.apply_config(cfg, false, &self.ops, &mut self.host);
        }
    }

    /// 检查新版本测试里的当前时间（Unix 秒）。
    const UPDATE_NOW: u64 = 1_000_000;

    /// 模拟支持应用内更新的常驻程序发现 99.0.0，使用中文界面。
    fn update_rig(name: &str) -> Rig {
        let mut r = Rig::new(name, bare());
        r.h.enable_in_app_update();
        r.event(Event::ReleaseFetched(
            Ok(r#"{"tag_name":"v99.0.0"}"#.into()),
        ));
        r
    }

    /// 最近一次下发的菜单中的更新命令文字，没有更新时为 None。
    fn update_label(r: &Rig) -> Option<&str> {
        r.host
            .menus
            .last()
            .unwrap()
            .iter()
            .find_map(|item| match item {
                MenuItem::Command {
                    id: MENU_UPDATE,
                    label,
                    ..
                } => Some(label.as_str()),
                _ => None,
            })
    }

    /// 启动时补发缓存中的新版本，下载提示使用当前界面语言。
    #[test]
    fn update_notice_language_on_startup() {
        let mut r = Rig::before_start(
            "upd-lang-start",
            Config {
                language: Language::En,
                ..bare()
            },
            false,
        );
        r.h.updater
            .on_fetched(Ok(r#"{"tag_name":"v99.0.0"}"#.into()), UPDATE_NOW);
        r.h.on_started(&r.ops, &r.sops, &mut r.host);
        assert_eq!(
            r.host.update_notices[0].0,
            "TabTile 99.0.0 is available. Click to download."
        );
    }

    /// 英文界面发现新版本时，系统通知使用英文安装提示。
    #[test]
    fn update_notice_language_on_release_fetched() {
        let mut r = Rig::new(
            "upd-lang-fetch",
            Config {
                language: Language::En,
                ..bare()
            },
        );
        r.h.enable_in_app_update();
        r.event(Event::ReleaseFetched(
            Ok(r#"{"tag_name":"v99.0.0"}"#.into()),
        ));
        assert_eq!(
            r.host.update_notices[0].0,
            "TabTile 99.0.0 is available. Click to update."
        );
    }

    /// 首次通知未送达，切换界面语言后应按新语言补发同一版本。
    #[test]
    fn update_notice_language_on_config_retry() {
        let mut r = Rig::new("upd-lang-retry", bare());
        r.h.enable_in_app_update();
        r.host.update_notice_reply = Some(tabtile_platform::Notice::Failed);
        r.event(Event::ReleaseFetched(
            Ok(r#"{"tag_name":"v99.0.0"}"#.into()),
        ));
        assert_eq!(r.host.update_notices[0].0, "发现新版本 99.0.0，点击更新。");
        r.host.update_notice_reply = None;
        r.apply(Config {
            language: Language::En,
            ..bare()
        });
        assert_eq!(r.host.update_notices.len(), 2);
        assert_eq!(
            r.host.update_notices[1].0,
            "TabTile 99.0.0 is available. Click to update."
        );
    }

    /// 菜单和窗口都跟随界面语言，打开成功不另开浏览器。
    #[test]
    fn in_app_menu_click_opens_updater_not_page() {
        let mut r = update_rig("upd-install");
        assert_eq!(update_label(&r), Some("发现新版本 99.0.0，安装更新…"));
        assert_eq!(r.host.update_notices[0].0, "发现新版本 99.0.0，点击更新。");
        r.apply(Config {
            language: Language::En,
            ..bare()
        });
        assert_eq!(update_label(&r), Some("Install update 99.0.0…"));
        r.event(Event::Menu {
            id: MENU_UPDATE,
            target: None,
        });
        assert_eq!(r.host.updater_opens, [Lang::En]);
        assert!(r.host.opened.is_empty());
    }

    /// 失败的这次点击即打开发布页，菜单、设置和后续通知都退回下载。
    #[test]
    fn failed_updater_opens_page_and_reverts_entries() {
        let mut r = update_rig("upd-fail");
        r.hello(1, Role::Settings);
        assert!(last_state(&r.sent()).unwrap().1.update.in_app);
        r.host.updater_error = Some("无法打开更新窗口".into());
        r.event(Event::Menu {
            id: MENU_UPDATE,
            target: None,
        });
        let page = "https://github.com/Jason213/TabTile/releases/tag/v99.0.0";
        assert_eq!(r.host.opened, [page]);
        assert_eq!(update_label(&r), Some("发现新版本 99.0.0，前往下载…"));
        assert!(!last_state(&r.sent()).unwrap().1.update.in_app);
        r.event(Event::Menu {
            id: MENU_UPDATE,
            target: None,
        });
        assert_eq!(r.host.opened, [page, page]);
        assert_eq!(r.host.updater_opens, [Lang::Zh]);
        r.event(Event::ReleaseFetched(
            Ok(r#"{"tag_name":"v99.1.0"}"#.into()),
        ));
        assert_eq!(
            r.host.update_notices.last().unwrap().0,
            "发现新版本 99.1.0，点击前往下载。"
        );
    }

    /// 首次通知未送达也不能在跳过后补发，重读记录后只提示更高版本。
    #[test]
    fn skipped_version_stays_hidden_until_newer() {
        let mut r = Rig::new("upd-skip", bare());
        r.h.enable_in_app_update();
        r.host.update_notice_reply = Some(tabtile_platform::Notice::Failed);
        r.event(Event::ReleaseFetched(
            Ok(r#"{"tag_name":"v99.0.0"}"#.into()),
        ));
        r.host.update_notice_reply = None;
        r.hello(1, Role::Settings);
        r.sent();
        r.event(Event::UpdateSkipped("99.0.0".into()));
        assert_eq!(update_label(&r), None);
        let status = last_state(&r.sent()).unwrap().1.update;
        assert_eq!(status.skipped.as_deref(), Some("99.0.0"));
        assert!(status.available.is_none());
        r.h.updater = Updater::load(r.dir.join("update.json"), env!("CARGO_PKG_VERSION"));
        r.h.enable_in_app_update();
        r.apply(bare());
        assert_eq!(update_label(&r), None);
        assert_eq!(r.host.update_notices.len(), 1);
        assert_eq!(r.h.updater.status().skipped.as_deref(), Some("99.0.0"));
        r.event(Event::ReleaseFetched(
            Ok(r#"{"tag_name":"v99.1.0"}"#.into()),
        ));
        assert_eq!(update_label(&r), Some("发现新版本 99.1.0，安装更新…"));
        assert_eq!(r.host.update_notices.len(), 2);
        assert_eq!(r.h.updater.status().skipped, None);
    }

    /// 清单领先于缓存时，旧菜单和之后查到的同版都要隐藏。
    #[test]
    fn skip_records_window_version_not_menu_version() {
        let mut r = update_rig("upd-newer-window");
        r.event(Event::UpdateSkipped("99.1.0".into()));
        assert_eq!(update_label(&r), None);
        let saved = std::fs::read_to_string(r.dir.join("update.json")).unwrap();
        assert_eq!(
            tabtile_core::update::parse_record(&saved)
                .skipped
                .as_deref(),
            Some("99.1.0")
        );
        r.event(Event::ReleaseFetched(
            Ok(r#"{"tag_name":"v99.1.0"}"#.into()),
        ));
        assert_eq!(update_label(&r), None);
        assert_eq!(r.host.update_notices.len(), 1);
    }

    /// 通知点击附带的第一次重新打开不应让设置窗口盖住更新窗口，再次打开应正常启动设置。
    #[test]
    fn reopen_right_after_notice_click_is_ignored_once() {
        let mut r = update_rig("reopen-notice");
        r.event_at(
            Event::UpdateNoticeClicked(r.host.update_notices[0].1.clone()),
            10_000,
        );
        assert_eq!(r.host.updater_opens, [Lang::Zh]);
        r.event_at(Event::Reopen, 10_500);
        assert!(r.sops.spawned.borrow().is_empty());
        r.event_at(Event::Reopen, 10_501);
        assert_eq!(r.sops.spawned.borrow().as_slice(), ["ep-test"]);
    }

    /// 没点通知时重新打开会启动设置，点击超过两秒后重新打开会把已有设置窗口置前。
    #[test]
    fn reopen_without_notice_click_opens_settings() {
        let mut r = update_rig("reopen-normal");
        r.event_at(Event::Reopen, 100);
        assert_eq!(r.sops.spawned.borrow().as_slice(), ["ep-test"]);
        r.hello(1, Role::Settings);
        r.sent();
        r.event_at(
            Event::UpdateNoticeClicked(r.host.update_notices[0].1.clone()),
            10_000,
        );
        r.event_at(Event::Reopen, 12_001);
        assert_eq!(r.sent(), vec![(1, ServerMsg::Raise { page: None })]);
    }

    /// 跳过后再点已送达的旧通知，只打开通知自己的发布页。
    #[test]
    fn old_notice_without_update_opens_its_page() {
        let mut r = update_rig("upd-old-notice");
        r.event(Event::UpdateSkipped("99.0.0".into()));
        let old = "https://github.com/Jason213/TabTile/releases/tag/v98.0.0";
        r.event(Event::UpdateNoticeClicked(old.into()));
        assert_eq!(r.host.opened, [old]);
        assert!(r.host.updater_opens.is_empty());
    }

    /// 有更新时，点通知与点菜单使用同一更新窗口；启动失败时回退到当前版本的发布页。
    #[test]
    fn notice_click_opens_updater_when_available() {
        let mut r = update_rig("upd-notice-install");
        r.event(Event::UpdateNoticeClicked(
            r.host.update_notices[0].1.clone(),
        ));
        assert_eq!(r.host.updater_opens, [Lang::Zh]);
        assert!(r.host.opened.is_empty());
        r.host.updater_error = Some("无法打开更新窗口".into());
        r.event(Event::UpdateNoticeClicked(
            "https://example.com/v98.0.0".into(),
        ));
        assert_eq!(
            r.host.opened,
            ["https://github.com/Jason213/TabTile/releases/tag/v99.0.0"]
        );
        assert_eq!(update_label(&r), Some("发现新版本 99.0.0，前往下载…"));
    }

    /// 未启用应用内更新时，入口保留下载文案，通知仍使用自身的网址。
    #[test]
    fn not_in_app_keeps_download_texts_and_actions() {
        let mut r = Rig::new("upd-download", bare());
        r.event(Event::ReleaseFetched(
            Ok(r#"{"tag_name":"v99.0.0"}"#.into()),
        ));
        assert!(!r.h.updater.status().in_app);
        assert_eq!(update_label(&r), Some("发现新版本 99.0.0，前往下载…"));
        assert_eq!(
            r.host.update_notices[0].0,
            "发现新版本 99.0.0，点击前往下载。"
        );
        let old = "https://github.com/Jason213/TabTile/releases/tag/v98.0.0";
        r.event(Event::UpdateNoticeClicked(old.into()));
        r.event(Event::Menu {
            id: MENU_UPDATE,
            target: None,
        });
        assert_eq!(
            r.host.opened,
            [
                old,
                "https://github.com/Jason213/TabTile/releases/tag/v99.0.0"
            ]
        );
        assert!(r.host.updater_opens.is_empty());
    }

    /// 安装程序请求退出时，按正常退出处理。
    #[test]
    fn quit_for_update_quits_host() {
        let mut r = Rig::new("upd-quit", bare());
        r.event(Event::QuitForUpdate);
        assert_eq!(r.host.quits, 1);
    }

    /// 安装请求仅接受设置连接，失败时同样推送降级后的状态。
    #[test]
    fn install_update_message_opens_updater() {
        let mut r = update_rig("upd-ipc");
        r.hello(2, Role::Launcher);
        r.send(2, ClientMsg::InstallUpdate);
        assert!(r.host.updater_opens.is_empty());
        r.hello(1, Role::Settings);
        r.sent();
        r.send(1, ClientMsg::InstallUpdate);
        assert_eq!(r.host.updater_opens, [Lang::Zh]);
        assert!(r.host.opened.is_empty());
        r.host.updater_error = Some("无法加载".into());
        r.send(1, ClientMsg::InstallUpdate);
        assert_eq!(
            r.host.opened,
            ["https://github.com/Jason213/TabTile/releases/tag/v99.0.0"]
        );
        assert_eq!(update_label(&r), Some("发现新版本 99.0.0，前往下载…"));
        assert!(!last_state(&r.sent()).unwrap().1.update.in_app);
    }

    #[test]
    fn started_arms_update_timer() {
        use crate::update::TIMER_UPDATE;
        use tabtile_core::update::FIRST_CHECK_MS;
        let r = Rig::new("upd-start", Config::default());
        assert!(
            r.host
                .ui_calls
                .contains(&format!("after({FIRST_CHECK_MS},{TIMER_UPDATE})"))
        );
    }

    #[test]
    fn tabs_timeout_reaches_switcher_and_update_timer_survives() {
        use crate::switcher::TIMER_TABS;
        use crate::update::TIMER_UPDATE;
        let mut r = Rig::new("tabs-timeout", Config::default());
        let chrome = if cfg!(windows) {
            "chrome.exe"
        } else {
            "com.google.Chrome"
        };
        let mut snap = crate::fakes::three_windows();
        for w in &mut snap.windows {
            w.app = chrome.into();
        }
        snap.frontmost_app = Some(chrome.into());
        snap.focused_window = snap.windows.first().map(|w| w.key);
        *r.ops.snaps.borrow_mut() = vec![snap].into();
        let t0 = 5_000;
        r.event_at(
            Event::SwitcherOpen {
                set: 2,
                reverse: false,
                at_ms: t0,
            },
            t0,
        );
        assert_eq!(r.ops.tab_requests().len(), 1);
        r.event_at(Event::Timer(TIMER_TABS), t0 + 100);
        let calls = &r.host.ui_calls;
        assert!(
            calls.contains(&format!("after(300,{TIMER_TABS})")),
            "{calls:?}"
        );
        assert!(!calls.contains(&"show".to_owned()), "{calls:?}");
        r.event_at(Event::Timer(TIMER_TABS), t0 + 400);
        assert!(
            r.host.ui_calls.contains(&"show".to_owned()),
            "{:?}",
            r.host.ui_calls
        );
        r.event(Event::Timer(TIMER_UPDATE));
        assert_eq!(r.host.fetches.len(), 1);
        assert!(!r.host.ui_calls.contains(&format!("cancel({TIMER_UPDATE})")));
    }

    #[test]
    fn fetched_new_version_adds_menu_item_notifies_and_reaches_settings() {
        use crate::menu::MENU_UPDATE;
        use crate::update::TIMER_UPDATE;
        let mut r = Rig::new("upd-found", Config::default());
        r.event(Event::Timer(TIMER_UPDATE));
        assert_eq!(r.host.fetches.len(), 1);
        r.event(Event::ReleaseFetched(
            Ok(r#"{"tag_name":"v99.0.0"}"#.into()),
        ));
        let menu = r.host.menus.last().unwrap();
        assert!(matches!(
            &menu[0],
            MenuItem::Command {
                id: MENU_UPDATE,
                ..
            }
        ));
        assert_eq!(r.host.update_notices.len(), 1);
        let status = r.h.state(&r.ops, &r.sops).update;
        assert_eq!(status.available.unwrap().version, "99.0.0");
        assert_eq!(status.last_check, Some(UPDATE_NOW));
    }

    #[test]
    fn update_menu_click_opens_release_page() {
        use crate::menu::MENU_UPDATE;
        use crate::update::TIMER_UPDATE;
        let mut r = Rig::new("upd-click", Config::default());
        r.event(Event::Timer(TIMER_UPDATE));
        r.event(Event::ReleaseFetched(
            Ok(r#"{"tag_name":"v99.0.0"}"#.into()),
        ));
        r.event(Event::Menu {
            id: MENU_UPDATE,
            target: None,
        });
        assert_eq!(
            r.host.opened,
            vec!["https://github.com/Jason213/TabTile/releases/tag/v99.0.0".to_owned()]
        );
    }

    #[test]
    fn turning_off_update_check_hides_menu_item() {
        use crate::menu::MENU_UPDATE;
        use crate::update::TIMER_UPDATE;
        let mut r = Rig::new("upd-off", Config::default());
        r.event(Event::Timer(TIMER_UPDATE));
        r.event(Event::ReleaseFetched(
            Ok(r#"{"tag_name":"v99.0.0"}"#.into()),
        ));
        r.apply(Config {
            update_check: false,
            ..Config::default()
        });
        let menu = r.host.menus.last().unwrap();
        assert!(!menu.iter().any(|i| matches!(
            i,
            MenuItem::Command {
                id: MENU_UPDATE,
                ..
            }
        )));
    }

    /// macOS 异步通知的结果经 `UpdateNoticeDone` 回到检查器，系统接受后才记为已提醒。
    #[test]
    fn update_notice_done_marks_version_notified() {
        use crate::update::TIMER_UPDATE;
        let mut r = Rig::new("upd-notice", Config::default());
        r.host.update_notice_reply = Some(tabtile_platform::Notice::Pending);
        r.event(Event::Timer(TIMER_UPDATE));
        r.event(Event::ReleaseFetched(
            Ok(r#"{"tag_name":"v99.0.0"}"#.into()),
        ));
        r.event(Event::UpdateNoticeDone(true));
        let record = std::fs::read_to_string(r.dir.join("update.json")).unwrap();
        assert!(record.contains(r#""notified":"v99.0.0""#), "{record}");
    }

    /// 最后一条 State 的 ack 与内容。
    fn last_state(sent: &[(u64, ServerMsg)]) -> Option<(Option<u64>, tabtile_ipc::State)> {
        sent.iter().rev().find_map(|(_, m)| match m {
            ServerMsg::State { ack, state } => Some((*ack, (**state).clone())),
            _ => None,
        })
    }

    fn errors(sent: &[(u64, ServerMsg)]) -> Vec<String> {
        sent.iter()
            .filter_map(|(_, m)| match m {
                ServerMsg::Error { message } => Some(message.clone()),
                _ => None,
            })
            .collect()
    }

    /// 布局快捷键全部清空的配置（注册集合只含用例自己绑的）。
    fn bare() -> Config {
        let mut cfg = Config {
            language: Language::ZhHans,
            ..Config::default()
        };
        cfg.bindings.values_mut().for_each(|v| *v = None);
        cfg
    }

    fn with_move_up(sc: &str) -> Config {
        let mut cfg = bare();
        cfg.bindings
            .insert(Action::MoveUp, Some(sc.parse().unwrap()));
        cfg
    }

    /// Apply 切换语言后，已下发的菜单和应答状态保持一致。
    #[test]
    fn apply_language_rebuilds_menu() {
        use tabtile_core::{config::Language, i18n::Lang};
        let mut r = Rig::new("apply-lang", bare());
        r.hello(1, Role::Settings);
        for (pref, lang, label) in [
            (
                Language::En,
                Lang::En,
                if cfg!(windows) {
                    "&Settings…"
                } else {
                    "Settings…"
                },
            ),
            (
                Language::ZhHans,
                Lang::Zh,
                if cfg!(windows) {
                    "设置(&S)…"
                } else {
                    "设置…"
                },
            ),
        ] {
            let mut cfg = bare();
            cfg.language = pref;
            r.send(
                1,
                ClientMsg::Apply {
                    seq: 1,
                    config: to_value(&cfg),
                },
            );
            assert!(
                matches!(&r.host.menus.last().unwrap()[0], MenuItem::Command {label:s,..} if s==label)
            );
            assert_eq!(last_state(&r.sent()).unwrap().1.lang, lang);
        }
    }

    /// 拒绝高版本配置时使用当前语言，并保留原文件字节。
    #[test]
    fn import_rejection_in_english() {
        let mut cfg = bare();
        cfg.language = tabtile_core::config::Language::En;
        let mut r = Rig::new("import-lang", cfg);
        std::fs::write(r.path(), "original").unwrap();
        r.hello(1, Role::Settings);
        r.send(
            1,
            ClientMsg::Import {
                seq: 5,
                config: serde_json::json!({"version":2}),
            },
        );
        assert_eq!(
            errors(&r.sent()),
            ["Cannot import: Unsupported configuration version 2"]
        );
        assert_eq!(std::fs::read(r.path()).unwrap(), b"original");
    }

    #[test]
    fn hello_replies_state() {
        let mut r = Rig::new("hello", bare());
        r.hello(1, Role::Settings);
        let sent = r.sent();
        assert!(matches!(
            sent[0],
            (1, ServerMsg::Hello { protocol: PROTOCOL })
        ));
        let (ack, state) = last_state(&sent).unwrap();
        assert_eq!(ack, None);
        assert_eq!(state.config, to_value(&bare()));
        assert_eq!(state.version, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn older_settings_preserve_function_keys_until_explicitly_cleared() {
        let mut cfg = bare();
        cfg.function_keys
            .push(tabtile_core::function_keys::Rule::new("org.test", "F4", "f16").unwrap());
        let mut r = Rig::new("apply-old-function-keys", cfg);
        r.hello(1, Role::Settings);
        let mut old = to_value(&bare());
        old.as_object_mut().unwrap().remove("function_keys");
        r.send(
            1,
            ClientMsg::Apply {
                seq: 1,
                config: old,
            },
        );
        assert_eq!(r.h.cfg.function_keys.len(), 1);
        r.send(
            1,
            ClientMsg::Apply {
                seq: 2,
                config: to_value(&bare()),
            },
        );
        assert!(r.h.cfg.function_keys.is_empty());
    }

    #[test]
    fn server_rejects_mismatched_hello() {
        let mut r = Rig::new("mismatch", bare());
        r.send(
            1,
            ClientMsg::Hello {
                protocol: PROTOCOL + 1,
                role: Role::Settings,
            },
        );
        let sent = r.sent();
        assert_eq!(sent, vec![(1, ServerMsg::Hello { protocol: PROTOCOL })]);
        assert_eq!(r.h.bridge.closed(), vec![1]);
        r.send(
            1,
            ClientMsg::Apply {
                seq: 1,
                config: to_value(&with_move_up("ctrl+alt+shift+k")),
            },
        );
        assert_eq!(r.h.cfg, bare(), "未握手的连接不能改配置");
        assert!(!r.path().exists());
    }

    #[test]
    fn rejected_connection_cannot_hello_again() {
        let mut r = Rig::new("rejected-again", bare());
        let cfg = to_value(&with_move_up("ctrl+alt+shift+k"));
        // 版本不符、首条不是 Hello、Launcher 越权，三种拒绝之后同一连接都不能再握手。
        let rejects: [Vec<ClientMsg>; 3] = [
            vec![ClientMsg::Hello {
                protocol: PROTOCOL + 1,
                role: Role::Settings,
            }],
            vec![ClientMsg::GetState],
            vec![
                ClientMsg::Hello {
                    protocol: PROTOCOL,
                    role: Role::Launcher,
                },
                ClientMsg::GetState,
            ],
        ];
        for (i, first) in rejects.into_iter().enumerate() {
            let conn = 10 + i as u64;
            for m in first {
                r.send(conn, m);
            }
            r.sent();
            r.hello(conn, Role::Settings);
            r.send(
                conn,
                ClientMsg::Apply {
                    seq: 1,
                    config: cfg.clone(),
                },
            );
            let sent = r.sent();
            assert!(sent.iter().all(|(c, _)| *c != conn), "{i}: {sent:?}");
            assert_eq!(r.h.cfg, bare(), "{i}: 被拒绝的连接不能改配置");
            assert_eq!(r.h.settings_conn, None, "{i}");
        }
    }

    #[test]
    fn message_before_hello_closes() {
        let mut r = Rig::new("before-hello", bare());
        r.send(1, ClientMsg::GetState);
        assert!(last_state(&r.sent()).is_none());
        assert_eq!(r.h.bridge.closed(), vec![1]);
    }

    #[test]
    fn apply_resyncs_hotkeys_and_saves() {
        let mut r = Rig::new("apply", bare());
        r.hello(1, Role::Settings);
        r.sent();
        let cfg = with_move_up("ctrl+alt+shift+k");
        r.send(
            1,
            ClientMsg::Apply {
                seq: 7,
                config: to_value(&cfg),
            },
        );
        let id = crate::state::hotkey_id(Command::Action(Action::MoveUp));
        assert_eq!(r.host.registered, vec![id]);
        assert_eq!(
            std::fs::read_to_string(r.path()).unwrap(),
            to_json_string(&cfg)
        );
        let sent = r.sent();
        assert!(matches!(
            sent.last(),
            Some((1, ServerMsg::State { ack: Some(7), .. }))
        ));
    }

    /// 布局动作与切换器互换组合后两边都生效：切换器先放开旧组合，布局动作才注册得上。
    #[test]
    fn apply_swaps_combo_with_switcher() {
        let mut old = with_move_up("ctrl+alt+shift+k");
        old.switcher.sets[0].shortcut = sc("ctrl+alt+j");
        let mut r = Rig::new("apply-swap", old.clone());
        r.hello(1, Role::Settings);
        r.sent();
        let mut new = with_move_up("ctrl+alt+j");
        new.switcher.sets[0].shortcut = sc("ctrl+alt+shift+k");
        for cfg in [&new, &old] {
            r.send(
                1,
                ClientMsg::Apply {
                    seq: 1,
                    config: to_value(cfg),
                },
            );
            let (_, state) = last_state(&r.sent()).unwrap();
            assert!(state.conflicts.is_empty(), "{:?}", state.conflicts);
            let id = crate::state::hotkey_id(Command::Action(Action::MoveUp));
            assert_eq!(r.host.registered, vec![id]);
            assert!(
                r.host
                    .switcher_triggers
                    .iter()
                    .any(|t| t.shortcut == cfg.switcher.sets[0].shortcut)
            );
        }
    }

    #[test]
    fn apply_rejects_config_with_warnings() {
        let mut r = Rig::new("apply-warn", bare());
        r.hello(1, Role::Settings);
        r.sent();
        let mut v = to_value(&with_move_up("ctrl+alt+shift+k"));
        v["layout"]["repeat_mode"] = "bogus".into();
        r.send(1, ClientMsg::Apply { seq: 2, config: v });
        let sent = r.sent();
        assert_eq!(errors(&sent).len(), 1, "{sent:?}");
        assert!(errors(&sent)[0].contains("repeat_mode"), "{sent:?}");
        assert_eq!(last_state(&sent).unwrap().0, Some(2));
        assert_eq!(r.h.cfg, bare());
        assert!(!r.path().exists());
    }

    #[test]
    fn apply_cancels_open_session() {
        let mut r = Rig::new("apply-session", bare());
        r.hello(1, Role::Settings);
        let open = Event::SwitcherOpen {
            set: 0,
            reverse: false,
            at_ms: 0,
        };
        assert!(r.h.switcher_event(open, 0, &r.ops, &mut r.host).is_none());
        assert!(r.h.switcher.is_active());
        r.send(
            1,
            ClientMsg::Apply {
                seq: 1,
                config: to_value(&with_move_up("ctrl+alt+shift+k")),
            },
        );
        assert!(!r.h.switcher.is_active(), "会话已结束");
        assert!(
            !r.ops.calls().iter().any(|c| c.starts_with("activate")),
            "按取消结束，不切换"
        );
    }

    #[test]
    fn apply_reports_save_failure() {
        let mut r = Rig::new("save-fail", bare());
        std::fs::create_dir_all(r.path()).unwrap();
        r.hello(1, Role::Settings);
        r.sent();
        let cfg = with_move_up("ctrl+alt+shift+k");
        r.send(
            1,
            ClientMsg::Apply {
                seq: 3,
                config: to_value(&cfg),
            },
        );
        let id = crate::state::hotkey_id(Command::Action(Action::MoveUp));
        assert_eq!(r.host.registered, vec![id], "新配置照常生效");
        let sent = r.sent();
        assert!(
            errors(&sent)
                .iter()
                .any(|e| e.starts_with("配置已生效，但保存失败：")),
            "{sent:?}"
        );
        let (ack, state) = last_state(&sent).unwrap();
        assert_eq!(ack, Some(3));
        assert_eq!(state.config, to_value(&cfg));
    }

    #[test]
    fn apply_keeps_unreadable_original() {
        let mut r = Rig::new("unreadable-keep", bare());
        std::fs::write(r.path(), b"{broken").unwrap();
        r.h.config_unreadable(Localized::render(|_| "配置文件不是合法 JSON".into()));
        r.hello(1, Role::Settings);
        let (_, state) = last_state(&r.sent()).unwrap();
        let before = state.config_notice.unwrap_or_default();
        assert!(before.contains("修改设置时会先把原文件备份"), "{before}");
        let cfg = with_move_up("ctrl+alt+shift+k");
        r.send(
            1,
            ClientMsg::Apply {
                seq: 3,
                config: to_value(&cfg),
            },
        );
        let backup = r.path().with_file_name("config.json.unreadable");
        assert_eq!(
            std::fs::read(&backup).unwrap(),
            b"{broken",
            "原文件原样备份"
        );
        let saved = std::fs::read_to_string(r.path()).unwrap();
        assert_eq!(parse(&saved).source, LoadSource::Parsed, "新配置写入");
        let (ack, state) = last_state(&r.sent()).unwrap();
        assert_eq!(ack, Some(3));
        let after = state.config_notice.unwrap_or_default();
        assert!(after.contains("原文件已备份为"), "{after}");
        // 只备份一次：之后的保存不再覆盖备份。
        r.send(
            1,
            ClientMsg::Apply {
                seq: 4,
                config: to_value(&bare()),
            },
        );
        assert_eq!(std::fs::read(&backup).unwrap(), b"{broken");
    }

    #[test]
    fn unreadable_backup_failure_keeps_original() {
        let mut r = Rig::new("unreadable-fail", bare());
        std::fs::write(r.path(), b"{broken").unwrap();
        // 备份目标被目录占住，复制失败。
        std::fs::create_dir_all(r.path().with_file_name("config.json.unreadable")).unwrap();
        r.h.config_unreadable(Localized::render(|_| "配置文件不是合法 JSON".into()));
        r.hello(1, Role::Settings);
        r.sent();
        let cfg = with_move_up("ctrl+alt+shift+k");
        r.send(
            1,
            ClientMsg::Apply {
                seq: 3,
                config: to_value(&cfg),
            },
        );
        assert_eq!(std::fs::read(r.path()).unwrap(), b"{broken", "原文件不动");
        let sent = r.sent();
        assert!(
            errors(&sent)
                .iter()
                .any(|e| e.contains("无法备份无法读取的原配置")),
            "{sent:?}"
        );
        let id = crate::state::hotkey_id(Command::Action(Action::MoveUp));
        assert_eq!(r.host.registered, vec![id], "新配置照常生效");
    }

    #[test]
    fn import_rejects_unreadable() {
        let mut r = Rig::new("import-bad", bare());
        r.hello(1, Role::Settings);
        r.sent();
        for v in [serde_json::json!([]), serde_json::json!({"version": 2})] {
            r.send(1, ClientMsg::Import { seq: 4, config: v });
            let sent = r.sent();
            assert!(
                errors(&sent).iter().any(|e| e.starts_with("无法导入：")),
                "{sent:?}"
            );
        }
        assert_eq!(r.h.cfg, bare());
        assert!(!r.path().exists());
    }

    #[test]
    fn import_backup_is_byte_copy() {
        let mut r = Rig::new("import-backup", bare());
        std::fs::write(r.path(), "{ \"version\": 1, \"hand\": \"edited\" }\n").unwrap();
        r.hello(1, Role::Settings);
        r.sent();
        r.send(
            1,
            ClientMsg::Import {
                seq: 5,
                config: to_value(&with_move_up("ctrl+alt+shift+k")),
            },
        );
        assert_eq!(
            std::fs::read_to_string(r.dir.join("config.json.before-import")).unwrap(),
            "{ \"version\": 1, \"hand\": \"edited\" }\n"
        );
        assert_eq!(r.h.cfg, with_move_up("ctrl+alt+shift+k"));
    }

    #[test]
    fn import_backup_failure_aborts() {
        let mut r = Rig::new("import-backup-fail", bare());
        std::fs::write(r.path(), "{}\n").unwrap();
        std::fs::create_dir_all(r.dir.join("config.json.before-import")).unwrap();
        r.hello(1, Role::Settings);
        r.sent();
        r.send(
            1,
            ClientMsg::Import {
                seq: 6,
                config: to_value(&with_move_up("ctrl+alt+shift+k")),
            },
        );
        let sent = r.sent();
        assert!(
            errors(&sent)
                .iter()
                .any(|e| e.starts_with("无法备份当前配置，已取消导入：")),
            "{sent:?}"
        );
        assert_eq!(r.h.cfg, bare());
        assert_eq!(std::fs::read_to_string(r.path()).unwrap(), "{}\n");
    }

    #[test]
    fn menu_icon_follows_config() {
        let mut r = Rig::new("menu-icon", bare());
        assert_eq!(r.host.menu_icon.last(), Some(&true), "启动时按配置");
        r.hello(1, Role::Settings);
        let mut cfg = bare();
        cfg.menu_icon = false;
        r.send(
            1,
            ClientMsg::Apply {
                seq: 1,
                config: to_value(&cfg),
            },
        );
        assert_eq!(r.host.menu_icon.last(), Some(&false));
        cfg.menu_icon = true;
        r.send(
            1,
            ClientMsg::Apply {
                seq: 2,
                config: to_value(&cfg),
            },
        );
        assert_eq!(r.host.menu_icon.last(), Some(&true));
    }

    #[test]
    fn thumbnails_on_apply_requests_capture() {
        let mut r = Rig::new("thumbs", bare());
        r.ops.capture_allowed.set(false);
        r.hello(1, Role::Settings);
        let mut cfg = bare();
        cfg.switcher.sets[1].style = tabtile_core::switcher::Style::Thumbnails;
        r.send(
            1,
            ClientMsg::Apply {
                seq: 1,
                config: to_value(&cfg),
            },
        );
        assert_eq!(r.host.capture_calls, vec!["request_screen_capture"]);
    }

    #[test]
    fn state_conflicts_follow_reindex() {
        use tabtile_core::custom::{CustomSize, Position, TargetDisplay};
        let custom = |name: &str, sc: &str| CustomSize {
            name: name.into(),
            shortcut: Some(sc.parse().unwrap()),
            position: Position::Center,
            width: Some(0.5),
            height: None,
            display: TargetDisplay::Same,
        };
        let targets = |r: &Rig| {
            last_state(&r.sent())
                .unwrap()
                .1
                .conflicts
                .iter()
                .map(|c| c.target)
                .collect::<Vec<_>>()
        };
        // 两项同一组合：第二项重复。
        let mut cfg = bare();
        cfg.custom_sizes = vec![
            custom("a", "ctrl+alt+shift+k"),
            custom("b", "ctrl+alt+shift+k"),
        ];
        let mut r = Rig::new("reindex", cfg.clone());
        r.hello(1, Role::Settings);
        assert_eq!(targets(&r), vec![BindingTarget::Custom(1)]);
        cfg.custom_sizes.remove(0);
        r.send(
            1,
            ClientMsg::Apply {
                seq: 1,
                config: to_value(&cfg),
            },
        );
        assert_eq!(targets(&r), Vec::<BindingTarget>::new());
        // 第二项注册失败：删掉第一项后冲突挂到新的第 0 项。
        let mut cfg = bare();
        cfg.custom_sizes = vec![
            custom("a", "ctrl+alt+shift+j"),
            custom("b", "ctrl+alt+shift+m"),
        ];
        let mut r = Rig::new("reindex2", bare());
        let failing = crate::state::hotkey_id(Command::Custom(0));
        r.host.fail.push((failing, HotkeyError::Occupied));
        r.hello(1, Role::Settings);
        cfg.custom_sizes.remove(0);
        r.send(
            1,
            ClientMsg::Apply {
                seq: 1,
                config: to_value(&cfg),
            },
        );
        assert_eq!(targets(&r), vec![BindingTarget::Custom(0)]);
    }

    #[test]
    fn state_pushed_on_pause_toggle() {
        let mut r = Rig::new("pause", bare());
        r.hello(1, Role::Settings);
        r.sent();
        r.h.toggle_pause(&r.ops, &r.sops, &mut r.host);
        r.h.finish_event(true, &r.ops, &r.sops, &mut r.host);
        let (ack, state) = last_state(&r.sent()).unwrap();
        assert_eq!(ack, None);
        assert!(state.paused);
    }

    #[test]
    fn started_drains_queued_messages() {
        let dir = tmp("drain");
        let mut h = AppHandler::new(
            bare(),
            dir.join("config.json"),
            dir.join("logs"),
            Bridge::detached(Some("ep".into())),
            false,
        );
        h.bridge.push(Inbound::Msg {
            conn: 1,
            msg: ClientMsg::Hello {
                protocol: PROTOCOL,
                role: Role::Settings,
            },
        });
        let ops = FakeSwitcherOps::new(vec![]);
        let sops = FakeSettingsOps::default();
        let mut host = FakeHost::default();
        h.on_started(&ops, &sops, &mut host);
        let sent = h.bridge.take_sent();
        assert!(matches!(sent.first(), Some((1, ServerMsg::Hello { .. }))));
        assert!(last_state(&sent).is_some());
    }

    #[test]
    fn settings_menu_item_first() {
        let r = Rig::new("menu", bare());
        let menu = r.h.menu();
        assert!(
            matches!(
                menu[0],
                MenuItem::Command {
                    id: MENU_SETTINGS,
                    ..
                }
            ),
            "{:?}",
            menu[0]
        );
        assert_eq!(menu[1], MenuItem::Separator);
    }

    #[test]
    fn open_settings_raises_when_connected() {
        let mut r = Rig::new("open", bare());
        assert_eq!(r.h.open_settings(&r.sops, None), Ok(OpenSettings::Spawn));
        assert_eq!(r.sops.spawned.borrow().as_slice(), ["ep-test"]);
        assert_eq!(r.h.open_settings(&r.sops, None), Ok(OpenSettings::Pending));
        r.hello(1, Role::Settings);
        r.sent();
        assert_eq!(r.h.open_settings(&r.sops, None), Ok(OpenSettings::Raise));
        assert_eq!(r.sent(), vec![(1, ServerMsg::Raise { page: None })]);
        let mut failing = Rig::new("open-fail", bare());
        failing.sops.spawn_error = Some("找不到 tabtile-settings".into());
        assert!(failing.h.open_settings(&failing.sops, None).is_err());
    }

    #[test]
    fn about_opens_settings_on_about_page() {
        let about = Some(SettingsPage::About);
        let raise_about = ServerMsg::Raise { page: about };
        // 设置窗口已打开：置前并切到“关于”页。
        let mut r = Rig::new("about-open", bare());
        r.hello(1, Role::Settings);
        r.sent();
        assert_eq!(r.h.open_settings(&r.sops, about), Ok(OpenSettings::Raise));
        assert_eq!(r.sent(), vec![(1, raise_about.clone())]);
        // 设置窗口未打开：启动它，连上并收到状态后再切到“关于”页，之后的连接不再切换。
        let mut r = Rig::new("about-spawn", bare());
        assert_eq!(r.h.open_settings(&r.sops, about), Ok(OpenSettings::Spawn));
        assert_eq!(r.h.open_settings(&r.sops, None), Ok(OpenSettings::Pending));
        r.hello(1, Role::Settings);
        let sent: Vec<ServerMsg> = r.sent().into_iter().map(|(_, m)| m).collect();
        let state_at = sent
            .iter()
            .position(|m| matches!(m, ServerMsg::State { .. }));
        let raise_at = sent.iter().position(|m| *m == raise_about);
        assert!(state_at.is_some() && raise_at > state_at, "{sent:?}");
        r.h.on_disconnect(1, &r.sops, &mut r.host);
        r.hello(2, Role::Settings);
        assert!(!r.sent().iter().any(|(_, m)| *m == raise_about));
    }

    #[test]
    fn second_settings_connection_closed() {
        let mut r = Rig::new("second", bare());
        r.hello(1, Role::Settings);
        r.sent();
        r.hello(2, Role::Settings);
        let sent = r.sent();
        assert!(
            sent.contains(&(1, ServerMsg::Raise { page: None })),
            "{sent:?}"
        );
        assert!(r.h.bridge.closed().contains(&2));
        assert_eq!(r.h.settings_conn, Some(1));
    }

    #[test]
    fn launcher_gets_opened() {
        let mut r = Rig::new("launcher", bare());
        r.hello(3, Role::Launcher);
        r.send(3, ClientMsg::OpenSettings);
        let sent = r.sent();
        assert!(sent.contains(&(3, ServerMsg::Opened)), "{sent:?}");
        assert_eq!(r.sops.spawned.borrow().len(), 1);
    }

    #[test]
    fn launcher_spawn_failure_gets_error() {
        let mut r = Rig::new("launcher-fail", bare());
        r.sops.spawn_error = Some("找不到".into());
        r.hello(3, Role::Launcher);
        r.send(3, ClientMsg::OpenSettings);
        let sent = r.sent();
        assert!(!sent.contains(&(3, ServerMsg::Opened)), "{sent:?}");
        assert!(
            errors(&sent)
                .iter()
                .any(|e| e.starts_with("无法打开设置：")),
            "{sent:?}"
        );
        // 转发方没有界面（Windows 再次运行 TabTile 时）：由常驻进程给出用户看得到的提示。
        assert_eq!(r.host.notices, vec!["无法打开设置：找不到".to_owned()]);
    }

    #[test]
    fn launcher_cannot_apply() {
        let mut r = Rig::new("launcher-apply", bare());
        r.hello(3, Role::Launcher);
        r.send(
            3,
            ClientMsg::Apply {
                seq: 1,
                config: to_value(&with_move_up("ctrl+alt+shift+k")),
            },
        );
        assert!(r.h.bridge.closed().contains(&3));
        assert_eq!(r.h.cfg, bare());
        assert!(!r.path().exists());
    }

    #[test]
    fn requests_only_from_settings_conn() {
        let mut r = Rig::new("only-settings", bare());
        r.hello(1, Role::Settings);
        r.send(
            4,
            ClientMsg::SetLoginItem {
                seq: 1,
                enabled: true,
            },
        );
        assert!(r.h.bridge.closed().contains(&4));
        assert!(r.sops.login_sets.borrow().is_empty());
    }

    #[test]
    fn quit_from_settings_quits() {
        let mut r = Rig::new("quit", bare());
        r.hello(1, Role::Settings);
        r.send(1, ClientMsg::Quit);
        assert_eq!(r.host.quits, 1);
    }

    /// 横排的一块显示器：左上角在 (x, 0)，可用区域去掉顶部 25。
    fn numbered_display(x: i32) -> tabtile_platform::Display {
        let frame = tabtile_platform::Rect {
            x,
            y: 0,
            w: 1000,
            h: 800,
        };
        tabtile_platform::Display {
            id: x as u64,
            frame,
            work: tabtile_platform::Rect {
                y: 25,
                h: 775,
                ..frame
            },
            scale: 1.0,
        }
    }

    /// 设置程序停在显示器页：按当前显示器顺序在各屏可用区域显示编号（1 起）。
    #[test]
    fn numbers_show_on_request() {
        let mut r = Rig::new("numbers-show", bare());
        *r.ops.displays.borrow_mut() = vec![numbered_display(0), numbered_display(1000)];
        r.hello(1, Role::Settings);
        r.send(1, ClientMsg::ShowDisplayNumbers { on: true });
        let d = r.ops.displays.borrow().clone();
        assert_eq!(r.host.numbers, [Some(d)]);
    }

    /// 离开显示器页：隐藏编号；没有显示时再要求隐藏不重复调用。
    #[test]
    fn numbers_hide_on_off() {
        let mut r = Rig::new("numbers-off", bare());
        r.hello(1, Role::Settings);
        r.send(1, ClientMsg::ShowDisplayNumbers { on: true });
        r.send(1, ClientMsg::ShowDisplayNumbers { on: false });
        r.send(1, ClientMsg::ShowDisplayNumbers { on: false });
        assert_eq!(r.host.numbers.len(), 2);
        assert_eq!(r.host.numbers[1], None);
    }

    /// 设置程序断开（关窗、退出、崩溃）：编号随之隐藏。
    #[test]
    fn numbers_hide_on_disconnect() {
        let mut r = Rig::new("numbers-disconnect", bare());
        r.hello(1, Role::Settings);
        r.send(1, ClientMsg::ShowDisplayNumbers { on: true });
        r.h.on_disconnect(1, &r.sops, &mut r.host);
        assert_eq!(r.host.numbers.last(), Some(&None));
    }

    /// 显示期间每次 GetState 重新取显示器：排布变了才重画，没变不重复调用。
    #[test]
    fn numbers_redraw_when_displays_change_on_get_state() {
        let mut r = Rig::new("numbers-redraw", bare());
        *r.ops.displays.borrow_mut() = vec![numbered_display(0)];
        r.hello(1, Role::Settings);
        r.send(1, ClientMsg::ShowDisplayNumbers { on: true });
        r.send(1, ClientMsg::GetState);
        assert_eq!(r.host.numbers.len(), 1);
        *r.ops.displays.borrow_mut() = vec![numbered_display(0), numbered_display(1000)];
        r.send(1, ClientMsg::GetState);
        let d = r.ops.displays.borrow().clone();
        assert_eq!(r.host.numbers.last(), Some(&Some(d)));
        assert_eq!(r.host.numbers.len(), 2);
    }

    /// 只改缩放倍率（可用区域不变，如 Windows 上无任务栏的屏改缩放）也要重画：角标尺寸随倍率变。
    #[test]
    fn numbers_redraw_when_only_scale_changes() {
        let mut r = Rig::new("numbers-scale", bare());
        *r.ops.displays.borrow_mut() = vec![numbered_display(0)];
        r.hello(1, Role::Settings);
        r.send(1, ClientMsg::ShowDisplayNumbers { on: true });
        r.ops.displays.borrow_mut()[0].scale = 1.5;
        r.send(1, ClientMsg::GetState);
        assert_eq!(r.host.numbers.len(), 2);
    }

    /// 只接受设置程序角色：启动器连接的请求忽略。
    #[test]
    fn numbers_ignored_from_launcher() {
        let mut r = Rig::new("numbers-launcher", bare());
        r.hello(2, Role::Launcher);
        r.send(2, ClientMsg::ShowDisplayNumbers { on: true });
        assert!(r.host.numbers.is_empty());
    }

    #[test]
    fn quit_from_launcher_is_dropped() {
        let mut r = Rig::new("quit-launcher", bare());
        r.hello(2, Role::Launcher);
        r.send(2, ClientMsg::Quit);
        assert_eq!(r.host.quits, 0);
        assert!(r.h.bridge.closed().contains(&2));
    }

    #[test]
    fn disconnect_clears_settings_conn() {
        let mut r = Rig::new("disconnect", bare());
        r.hello(1, Role::Settings);
        r.h.on_disconnect(1, &r.sops, &mut r.host);
        assert_eq!(r.h.settings_conn, None);
        let _ = Path::new("");
    }

    // ---- 录制流程 ----

    fn sc(s: &str) -> tabtile_core::shortcut::Shortcut {
        s.parse().unwrap()
    }

    fn outcomes(sent: &[(u64, ServerMsg)]) -> Vec<tabtile_ipc::RecordOutcome> {
        sent.iter()
            .filter_map(|(_, m)| match m {
                ServerMsg::Recorded { outcome } => Some(outcome.clone()),
                _ => None,
            })
            .collect()
    }

    /// 已连接设置窗口、move_up 绑在 ctrl+alt+shift+up 的处理者。
    fn recording_rig(name: &str) -> Rig {
        let mut r = Rig::new(name, with_move_up("ctrl+alt+shift+up"));
        r.hello(1, Role::Settings);
        r.sent();
        r
    }

    fn record(r: &mut Rig, seq: u64, target: BindingTarget) {
        r.send(1, ClientMsg::Record { seq, target });
    }

    fn recorded(r: &mut Rig, token: u32, shortcut: Option<&str>) {
        let shortcut = shortcut.map(sc);
        r.h.on_recorded(
            token,
            shortcut.map(Output::Shortcut),
            false,
            &r.ops,
            &r.sops,
            &mut r.host,
        );
    }

    /// 开着 Hyper Key 的录制用处理者。
    fn hyper_rig(name: &str) -> Rig {
        let mut cfg = with_move_up("ctrl+alt+shift+up");
        cfg.hyper.key = Some(tabtile_core::hyper::HyperKey::CapsLock);
        let mut r = Rig::new(name, cfg);
        r.hello(1, Role::Settings);
        r.sent();
        r
    }

    /// 开始录制只注销系统热键，不撤 Hyper 策略（录制期间由平台层避免 ✦ 误触发）。
    #[test]
    fn start_record_keeps_hyper_policy() {
        let mut r = hyper_rig("rec-hyper-keep");
        assert!(matches!(r.host.hyper_policies.last(), Some(Some(_))));
        let before = r.host.hyper_policies.len();
        record(&mut r, 1, BindingTarget::Action(Action::MoveDown));
        assert!(
            r.host.hyper_policies[before..].iter().all(Option::is_some),
            "{:?}",
            &r.host.hyper_policies[before..]
        );
    }

    /// 切换器组合不能用 Hyper Key 录：按住 Hyper 录到的组合拒绝且不改配置；同一组合用真实修饰键按出则照常判定。
    #[test]
    fn switcher_record_rejects_hyper() {
        let mut r = hyper_rig("rec-hyper-switcher");
        let before = r.h.cfg.switcher.sets[0].shortcut;
        record(&mut r, 1, BindingTarget::SwitcherSet(0));
        let token = *r.host.recordings.last().unwrap();
        r.h.on_recorded(
            token,
            Some(Output::Shortcut(sc("ctrl+alt+shift+cmd+k"))),
            true,
            &r.ops,
            &r.sops,
            &mut r.host,
        );
        let reason: String = i18n::HYPER_NOT_FOR_SWITCHER.text(r.h.state.lang).into();
        assert_eq!(
            outcomes(&r.sent()),
            [tabtile_ipc::RecordOutcome::Rejected {
                shortcut: Some("ctrl+alt+shift+cmd+k".into()),
                reason: reason.clone(),
            }]
        );
        assert_eq!(r.h.cfg.switcher.sets[0].shortcut, before);
        record(&mut r, 2, BindingTarget::SwitcherSet(0));
        let token = *r.host.recordings.last().unwrap();
        recorded(&mut r, token, Some("ctrl+alt+shift+cmd+k"));
        let got = outcomes(&r.sent());
        assert!(
            !got.iter().any(|o| matches!(o, tabtile_ipc::RecordOutcome::Rejected { reason: why, .. } if *why == reason)),
            "{got:?}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn function_key_notice_follows_language_and_clears_on_poll() {
        let mut r = Rig::new("function-notice", bare());
        r.hello(1, Role::Settings);
        r.sent();
        r.sops.function_key_notice = Some(i18n::Label {
            zh: "跳过 F4",
            en: "Skipped F4",
        });
        for (lang, expected) in [(Lang::Zh, "跳过 F4"), (Lang::En, "Skipped F4")] {
            r.h.state.lang = lang;
            r.send(1, ClientMsg::GetState);
            let (ack, state) = last_state(&r.sent()).unwrap();
            assert_eq!(ack, None);
            assert_eq!(state.function_key_notice.as_deref(), Some(expected));
            assert!(state.config_notice.is_none());
        }
        r.sops.function_key_notice = None;
        r.send(1, ClientMsg::GetState);
        assert!(
            last_state(&r.sent())
                .unwrap()
                .1
                .function_key_notice
                .is_none()
        );
    }

    /// 设置页的 Hyper 状态：关闭、缺授权、暂停由常驻进程判断，其余取平台上报的状态。
    #[test]
    fn state_reports_hyper_status() {
        use tabtile_core::hyper::{HyperKey, HyperStatus};
        let mut r = Rig::new("hyper-status", bare());
        assert_eq!(r.h.state(&r.ops, &r.sops).hyper, HyperStatus::Off);
        r.h.cfg.hyper.key = Some(HyperKey::CapsLock);
        r.sops.hyper_health.set(HyperStatus::MappingLost);
        assert_eq!(r.h.state(&r.ops, &r.sops).hyper, HyperStatus::MappingLost);
        r.h.state.paused = true;
        assert_eq!(r.h.state(&r.ops, &r.sops).hyper, HyperStatus::Paused);
        r.h.state.trusted = false;
        assert_eq!(
            r.h.state(&r.ops, &r.sops).hyper,
            HyperStatus::NoAccessibility
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn function_capture_rechecks_permission_without_foreground_or_poll() {
        for key in [None, Some("f7")] {
            let mut r = recording_rig("function-revoked");
            r.send(1, ClientMsg::RecordFunction { seq: 7 });
            let token = r.h.recording.as_ref().unwrap().token;
            let menus = r.host.menus.len();
            r.sops.untrusted.set(true);
            recorded(&mut r, token, key);
            let sent = r.sent();
            assert_eq!(outcomes(&sent), [RecordOutcome::Cancelled]);
            let (ack, state) = last_state(&sent).unwrap();
            assert_eq!(ack, Some(7));
            assert_eq!(state.accessibility, Some(false));
            assert_eq!(r.host.menus.len(), menus + 1);
            assert!(r.host.registered.is_empty());
            assert!(r.host.function_keys.is_empty());
            assert!(!r.path().exists());
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn function_capture_start_failure_and_disconnect_respect_revocation() {
        for fail in [true, false] {
            let mut r = recording_rig("function-revoked-exit");
            if fail {
                r.sops.untrusted.set(true);
                r.host.record_fail = Some("没有辅助功能权限".into());
            }
            r.send(1, ClientMsg::RecordFunction { seq: 7 });
            if fail {
                assert!(matches!(
                    &outcomes(&r.sent())[..],
                    [RecordOutcome::Rejected { .. }]
                ));
            } else {
                r.sops.untrusted.set(true);
                r.h.on_disconnect(1, &r.sops, &mut r.host);
                assert!(r.sent().is_empty());
            }
            assert!(!r.h.state.trusted);
            assert!(r.h.recording.is_none());
            assert!(r.host.registered.is_empty());
            assert!(!r.path().exists());
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn function_capture_revoked_or_paused_cancels_even_without_rules() {
        for configured in [false, true] {
            for pause in [false, true] {
                let mut r = recording_rig("function-cancel");
                if configured {
                    let mut cfg = r.h.cfg.clone();
                    cfg.function_keys
                        .push(tabtile_core::function_keys::Rule::new("demo", "f4", "f16").unwrap());
                    r.apply(cfg);
                }
                r.send(1, ClientMsg::RecordFunction { seq: 7 });
                let token = r.h.recording.as_ref().unwrap().token;
                if pause {
                    r.h.toggle_pause(&r.ops, &r.sops, &mut r.host);
                } else {
                    r.sops.untrusted.set(true);
                    r.send(1, ClientMsg::GetState);
                }
                assert!(
                    r.h.recording.is_none(),
                    "pause={pause} configured={configured}"
                );
                assert_eq!(r.host.record_ends, 1);
                let sent = r.sent();
                assert_eq!(outcomes(&sent), [RecordOutcome::Cancelled]);
                assert!(
                    sent.iter()
                        .any(|(_, m)| matches!(m, ServerMsg::State { ack: Some(7), .. }))
                );
                recorded(&mut r, token, Some("f7"));
                assert!(outcomes(&r.sent()).is_empty());
                assert!(!r.path().exists());
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn extended_function_capture_is_never_a_global_binding() {
        let mut r = recording_rig("function-extended");
        r.send(1, ClientMsg::RecordFunction { seq: 1 });
        let output = Output::Extended(sc("shift+f4").mods, 16);
        let token = r.h.recording.as_ref().unwrap().token;
        r.h.on_recorded(token, Some(output), false, &r.ops, &r.sops, &mut r.host);
        assert_eq!(
            outcomes(&r.sent()),
            [RecordOutcome::Captured {
                shortcut: "shift+f16".into()
            }]
        );
        record(&mut r, 2, BindingTarget::Action(Action::MoveDown));
        let token = r.h.recording.as_ref().unwrap().token;
        r.h.on_recorded(token, Some(output), false, &r.ops, &r.sops, &mut r.host);
        assert_eq!(outcomes(&r.sent()), [RecordOutcome::Cancelled]);
        assert!(!r.path().exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn function_draft_is_independent_of_layout_exclusions() {
        let mut r = recording_rig("function-draft-ignore");
        r.h.cfg.ignored_apps.push(APP_ID.to_owned());
        r.h.state.foreground_app = APP_ID.to_owned();
        assert!(!r.h.state.active(&r.h.cfg));
        r.send(1, ClientMsg::RecordFunction { seq: 1 });
        let token = r.h.recording.as_ref().unwrap().token;
        recorded(&mut r, token, Some("f7"));
        assert_eq!(
            outcomes(&r.sent()),
            [RecordOutcome::Captured {
                shortcut: "f7".into()
            }]
        );
        assert!(r.host.registered.is_empty());
        r.h.state.trusted = false;
        r.send(1, ClientMsg::RecordFunction { seq: 2 });
        assert!(matches!(
            &outcomes(&r.sent())[..],
            [RecordOutcome::Rejected { .. }]
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn function_capture_returns_draft_and_leaves_bindings_alone() {
        let mut r = recording_rig("function-draft");
        let before = to_value(&r.h.cfg);
        let keys = r.host.registered.clone();
        for (seq, key) in [
            (1, "f7"),
            (2, "shift+f4"),
            (3, "shift+cmd+right_bracket"),
            (4, "ctrl+alt+shift+up"),
        ] {
            r.send(1, ClientMsg::RecordFunction { seq });
            let token = r.h.recording.as_ref().unwrap().token;
            assert!(r.host.registered.is_empty());
            recorded(&mut r, token, Some(key));
            let sent = r.sent();
            assert_eq!(
                outcomes(&sent),
                vec![RecordOutcome::Captured {
                    shortcut: key.into()
                }]
            );
            assert_eq!(last_state(&sent).unwrap().0, Some(seq));
            assert_eq!(r.host.registered, keys);
            assert_eq!(to_value(&r.h.cfg), before);
        }
        capture_logs();
        r.send(1, ClientMsg::RecordFunction { seq: 5 });
        let token = r.h.recording.as_ref().unwrap().token;
        assert!(logged().contains(&format!(
            "ipc: record start target=FunctionDraft token={token}"
        )));
        r.send(1, ClientMsg::CancelRecord);
        let sent = r.sent();
        assert_eq!(outcomes(&sent), [RecordOutcome::Cancelled]);
        assert_eq!(last_state(&sent).unwrap().0, Some(5));
        assert!(matches!(sent[0].1, ServerMsg::Recorded { .. }));
        r.send(1, ClientMsg::CancelRecord);
        assert!(r.sent().is_empty());
        assert_eq!(r.host.registered, keys);
        assert_eq!(to_value(&r.h.cfg), before);
        let mut hyper = hyper_rig("function-hyper");
        hyper.send(1, ClientMsg::RecordFunction { seq: 1 });
        assert!(hyper.host.recordings.is_empty());
        assert!(matches!(
            &outcomes(&hyper.sent())[..],
            [RecordOutcome::Rejected { .. }]
        ));
    }

    #[test]
    fn record_suspends_and_restores_hotkeys() {
        let mut r = recording_rig("rec-suspend");
        let before = r.host.registered.clone();
        let triggers = r.host.switcher_triggers.clone();
        assert!(!before.is_empty() && !triggers.is_empty());
        record(&mut r, 1, BindingTarget::Action(Action::MoveDown));
        assert!(r.host.registered.is_empty(), "布局快捷键已注销");
        assert!(r.host.switcher_triggers.is_empty(), "切换器组合已清空");
        assert_eq!(r.host.recordings.len(), 1);
        let token = r.host.recordings[0];
        recorded(&mut r, token, None);
        assert!(r.host.record_ends >= 1);
        assert_eq!(r.host.registered, before);
        assert_eq!(r.host.switcher_triggers, triggers);
        let sent = r.sent();
        assert_eq!(outcomes(&sent), vec![tabtile_ipc::RecordOutcome::Cancelled]);
        assert_eq!(last_state(&sent).unwrap().0, Some(1));
    }

    #[test]
    fn record_saves_new_binding() {
        let mut r = recording_rig("rec-save");
        capture_logs();
        record(&mut r, 2, BindingTarget::Action(Action::MoveDown));
        let token = r.host.recordings[0];
        recorded(&mut r, token, Some("ctrl+alt+shift+down"));
        let logs = logged();
        assert!(logs.contains(&format!(
            "ipc: record start target=Action(MoveDown) token={token}"
        )));
        assert!(!logs.iter().any(|l| l.starts_with("ipc: record cancelled")));
        let sent = r.sent();
        assert_eq!(
            outcomes(&sent),
            vec![tabtile_ipc::RecordOutcome::Saved {
                shortcut: "ctrl+alt+shift+down".into()
            }]
        );
        assert_eq!(
            r.h.cfg.bindings[&Action::MoveDown],
            Some(sc("ctrl+alt+shift+down"))
        );
        let saved = tabtile_core::config::load(&r.path()).config;
        assert_eq!(
            saved.bindings[&Action::MoveDown],
            Some(sc("ctrl+alt+shift+down"))
        );
        assert_eq!(last_state(&sent).unwrap().0, Some(2));
    }

    /// 为“移到第 3 块显示器”录制：序号超出已配置长度时以未绑定补齐并保存；与已有组合重复时报冲突、配置不变。
    #[test]
    fn record_display_target_saves_and_conflicts() {
        let mut r = recording_rig("rec-display");
        record(&mut r, 1, BindingTarget::Display(2));
        let token = r.host.recordings[0];
        recorded(&mut r, token, Some("ctrl+alt+shift+3"));
        assert_eq!(
            outcomes(&r.sent()),
            vec![tabtile_ipc::RecordOutcome::Saved {
                shortcut: "ctrl+alt+shift+3".into()
            }]
        );
        assert_eq!(
            r.h.cfg.display_shortcuts,
            vec![None, None, Some(sc("ctrl+alt+shift+3"))]
        );
        let before = r.h.cfg.clone();
        record(&mut r, 2, BindingTarget::Display(0));
        let token = r.host.recordings[1];
        recorded(&mut r, token, Some("ctrl+alt+shift+up"));
        assert_eq!(
            outcomes(&r.sent()),
            vec![tabtile_ipc::RecordOutcome::Conflict {
                shortcut: "ctrl+alt+shift+up".into(),
                reason: "与「贴上」重复".into()
            }]
        );
        assert_eq!(r.h.cfg, before);
    }

    #[test]
    fn record_duplicate_reports_owner() {
        let mut r = recording_rig("rec-dup");
        let before = r.h.cfg.clone();
        record(&mut r, 1, BindingTarget::Action(Action::MoveDown));
        let token = r.host.recordings[0];
        recorded(&mut r, token, Some("ctrl+alt+shift+up"));
        assert_eq!(
            outcomes(&r.sent()),
            vec![tabtile_ipc::RecordOutcome::Conflict {
                shortcut: "ctrl+alt+shift+up".into(),
                reason: "与「贴上」重复".into()
            }]
        );
        assert_eq!(r.h.cfg, before);
        assert!(!r.path().exists());
    }

    #[test]
    fn rejected_candidate_never_written() {
        let mut r = recording_rig("rec-occupied");
        std::fs::write(r.path(), "{\"version\":1}\n").unwrap();
        let id = crate::state::hotkey_id(Command::Action(Action::MoveDown));
        r.host.fail.push((id, HotkeyError::Occupied));
        let before = r.h.cfg.clone();
        record(&mut r, 1, BindingTarget::Action(Action::MoveDown));
        let token = r.host.recordings[0];
        recorded(&mut r, token, Some("ctrl+alt+shift+down"));
        let got = outcomes(&r.sent());
        assert!(
            matches!(&got[..], [tabtile_ipc::RecordOutcome::Conflict { reason, .. }] if reason == "已被系统或其他程序占用"),
            "{got:?}"
        );
        assert_eq!(r.h.cfg, before, "恢复为录制前");
        assert_eq!(
            std::fs::read_to_string(r.path()).unwrap(),
            "{\"version\":1}\n"
        );
    }

    #[test]
    fn record_rejects_without_modifier() {
        let mut r = recording_rig("rec-nomod");
        record(&mut r, 1, BindingTarget::Action(Action::MoveDown));
        let token = r.host.recordings[0];
        recorded(&mut r, token, Some("shift+a"));
        let reason = if cfg!(windows) {
            "至少要包含 Ctrl、Alt 或 Win"
        } else {
            "至少要包含 ⌃、⌥ 或 ⌘"
        };
        assert_eq!(
            outcomes(&r.sent()),
            vec![tabtile_ipc::RecordOutcome::Rejected {
                shortcut: Some("shift+a".into()),
                reason: reason.into()
            }]
        );
    }

    #[test]
    fn record_refused_while_paused() {
        let mut r = recording_rig("rec-paused");
        r.h.toggle_pause(&r.ops, &r.sops, &mut r.host);
        record(&mut r, 3, BindingTarget::Action(Action::MoveDown));
        assert!(r.host.recordings.is_empty());
        let sent = r.sent();
        assert_eq!(
            outcomes(&sent),
            vec![tabtile_ipc::RecordOutcome::Rejected {
                shortcut: None,
                reason: "请先恢复全部快捷键再录制。".into()
            }]
        );
        assert_eq!(last_state(&sent).unwrap().0, Some(3));
    }

    #[test]
    fn record_refused_when_inactive() {
        let mut cfg = with_move_up("ctrl+alt+shift+up");
        cfg.ignored_apps = vec!["com.example.ignored".into()];
        let mut r = Rig::new("rec-inactive", cfg);
        r.hello(1, Role::Settings);
        r.h.foreground_app(
            "com.example.ignored".into(),
            true,
            &crate::fakes::FakeSwitcherOps::new(vec![]),
            &mut r.host,
        );
        r.sent();
        record(&mut r, 1, BindingTarget::Action(Action::MoveDown));
        assert!(r.host.recordings.is_empty());
        assert_eq!(
            outcomes(&r.sent()),
            vec![tabtile_ipc::RecordOutcome::Rejected {
                shortcut: None,
                reason: "快捷键当前未启用，无法检查冲突。".into()
            }]
        );
    }

    #[test]
    fn begin_failure_reports() {
        let mut r = recording_rig("rec-begin-fail");
        let before = r.host.registered.clone();
        r.host.record_fail = Some("没有辅助功能权限".into());
        record(&mut r, 1, BindingTarget::Action(Action::MoveDown));
        assert_eq!(r.host.registered, before, "快捷键恢复");
        let got = outcomes(&r.sent());
        assert!(
            matches!(&got[..], [tabtile_ipc::RecordOutcome::Rejected { shortcut: None, reason }] if reason.starts_with("无法开始录制：")),
            "{got:?}"
        );
    }

    #[test]
    fn record_new_set_appends_set() {
        let mut r = recording_rig("rec-newset");
        record(&mut r, 1, BindingTarget::NewSwitcherSet);
        let token = r.host.recordings[0];
        recorded(&mut r, token, Some("ctrl+grave"));
        assert_eq!(r.h.cfg.switcher.sets.len(), 4);
        assert_eq!(r.h.cfg.switcher.sets[3].shortcut, sc("ctrl+grave"));
    }

    #[test]
    fn record_new_set_conflict_uses_real_index() {
        let mut r = recording_rig("rec-newset-conflict");
        r.host.switcher_fail.push(3);
        record(&mut r, 1, BindingTarget::NewSwitcherSet);
        let token = r.host.recordings[0];
        recorded(&mut r, token, Some("ctrl+grave"));
        let got = outcomes(&r.sent());
        assert!(
            matches!(&got[..], [tabtile_ipc::RecordOutcome::Conflict { .. }]),
            "{got:?}"
        );
        assert_eq!(r.h.cfg.switcher.sets.len(), 3);
        assert!(!r.path().exists());
    }

    #[test]
    fn record_saved_save_failure_reports_error() {
        let mut r = recording_rig("rec-save-fail");
        std::fs::create_dir_all(r.path()).unwrap();
        record(&mut r, 1, BindingTarget::Action(Action::MoveDown));
        let token = r.host.recordings[0];
        recorded(&mut r, token, Some("ctrl+alt+shift+down"));
        let sent = r.sent();
        assert!(matches!(
            &outcomes(&sent)[..],
            [tabtile_ipc::RecordOutcome::Saved { .. }]
        ));
        assert!(
            errors(&sent)
                .iter()
                .any(|e| e.starts_with("配置已生效，但保存失败：")),
            "{sent:?}"
        );
        let id = crate::state::hotkey_id(Command::Action(Action::MoveDown));
        assert!(r.host.registered.contains(&id));
    }

    #[test]
    fn stale_token_ignored() {
        let mut r = recording_rig("rec-stale");
        record(&mut r, 1, BindingTarget::Action(Action::MoveDown));
        record(&mut r, 2, BindingTarget::Action(Action::MoveLeft));
        let (first, second) = (r.host.recordings[0], r.host.recordings[1]);
        assert_ne!(first, second);
        r.sent();
        recorded(&mut r, first, Some("ctrl+alt+shift+down"));
        assert!(outcomes(&r.sent()).is_empty(), "旧 token 的结果被丢弃");
        assert!(r.h.recording.is_some(), "录制仍在进行");
        recorded(&mut r, second, Some("ctrl+alt+shift+left"));
        assert_eq!(
            r.h.cfg.bindings[&Action::MoveLeft],
            Some(sc("ctrl+alt+shift+left"))
        );
    }

    #[test]
    fn disconnect_cancels_recording() {
        let mut r = recording_rig("rec-disconnect");
        let before = r.host.registered.clone();
        record(&mut r, 1, BindingTarget::Action(Action::MoveDown));
        r.sent();
        capture_logs();
        r.h.on_disconnect(1, &r.sops, &mut r.host);
        assert!(logged().contains(&"ipc: record cancelled reason=disconnect".into()));
        assert!(r.host.record_ends >= 1);
        assert_eq!(r.host.registered, before);
        assert!(r.h.recording.is_none());
        assert!(r.sent().is_empty(), "断开后不发送任何消息");
    }

    #[test]
    fn focus_change_cancels_recording() {
        let mut r = recording_rig("rec-focus");
        let before = r.host.registered.clone();
        let triggers = r.host.switcher_triggers.clone();
        record(&mut r, 1, BindingTarget::Action(Action::MoveDown));
        r.sent();
        let changed = r.h.on_foreground(
            "com.example.other".into(),
            true,
            &r.ops,
            &r.sops,
            &mut r.host,
        );
        assert!(changed);
        assert!(r.h.recording.is_none());
        assert_eq!(r.host.registered, before);
        assert_eq!(r.host.switcher_triggers, triggers);
        assert_eq!(
            outcomes(&r.sent()),
            vec![tabtile_ipc::RecordOutcome::Cancelled]
        );
    }

    #[test]
    fn focus_to_ignored_app_releases_keys() {
        let mut cfg = with_move_up("ctrl+alt+shift+up");
        cfg.ignored_apps = vec!["com.example.ignored".into()];
        let mut r = Rig::new("rec-focus-ignored", cfg);
        r.hello(1, Role::Settings);
        let triggers = r.host.switcher_triggers.clone();
        record(&mut r, 1, BindingTarget::Action(Action::MoveDown));
        r.h.on_foreground(
            "com.example.ignored".into(),
            true,
            &r.ops,
            &r.sops,
            &mut r.host,
        );
        assert!(r.h.recording.is_none());
        assert!(r.host.registered.is_empty(), "布局组合交给忽略应用");
        assert_eq!(r.host.switcher_triggers, triggers, "切换器组合恢复");
        assert_eq!(r.h.state.foreground_app, "com.example.ignored");
    }

    #[test]
    fn apply_during_recording_cancels_first() {
        let mut r = recording_rig("rec-apply");
        record(&mut r, 1, BindingTarget::Action(Action::MoveDown));
        let token = r.host.recordings[0];
        r.sent();
        capture_logs();
        r.send(
            1,
            ClientMsg::Apply {
                seq: 2,
                config: to_value(&with_move_up("ctrl+alt+shift+k")),
            },
        );
        assert!(logged().contains(&"ipc: record cancelled reason=request".into()));
        assert!(r.h.recording.is_none());
        let sent = r.sent();
        assert_eq!(outcomes(&sent), vec![tabtile_ipc::RecordOutcome::Cancelled]);
        assert_eq!(last_state(&sent).unwrap().0, Some(2));
        recorded(&mut r, token, Some("ctrl+alt+shift+down"));
        assert!(outcomes(&r.sent()).is_empty(), "取消后到达的结果被丢弃");
    }

    #[test]
    fn bind_preset_uses_judge() {
        let mut r = recording_rig("rec-bind");
        let first = r.h.cfg.switcher.sets[0].shortcut.to_string();
        r.send(
            1,
            ClientMsg::Bind {
                seq: 1,
                target: BindingTarget::SwitcherSet(1),
                shortcut: first,
            },
        );
        assert!(matches!(
            &outcomes(&r.sent())[..],
            [tabtile_ipc::RecordOutcome::Conflict { .. }]
        ));
        assert!(!r.path().exists());
        r.send(
            1,
            ClientMsg::Bind {
                seq: 2,
                target: BindingTarget::SwitcherSet(1),
                shortcut: "ctrl+grave".into(),
            },
        );
        assert!(matches!(
            &outcomes(&r.sent())[..],
            [tabtile_ipc::RecordOutcome::Saved { .. }]
        ));
        r.h.toggle_pause(&r.ops, &r.sops, &mut r.host);
        r.send(
            1,
            ClientMsg::Bind {
                seq: 3,
                target: BindingTarget::Action(Action::MoveDown),
                shortcut: "ctrl+alt+shift+down".into(),
            },
        );
        assert!(matches!(
            &outcomes(&r.sent())[..],
            [tabtile_ipc::RecordOutcome::Rejected { shortcut: None, .. }]
        ));
        assert_eq!(r.h.cfg.bindings[&Action::MoveDown], None);
    }
}
