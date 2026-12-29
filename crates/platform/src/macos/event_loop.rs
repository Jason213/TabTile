//! macOS 事件循环：NSApplication（Accessory）、菜单栏项、Carbon 热键、前台应用与焦点窗口通知、会话定时器，
//! 以及切换器需要的应用退出、Space 变化、锁屏通知。

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;
use std::ptr::{NonNull, null_mut};
use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AllocAnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationDidChangeScreenParametersNotification, NSEvent, NSEventModifierFlags, NSEventType,
    NSImage, NSMenu, NSMenuDelegate, NSMenuItem, NSRunningApplication, NSStatusBar, NSStatusItem,
    NSVariableStatusItemLength, NSWorkspace, NSWorkspaceActiveSpaceDidChangeNotification,
    NSWorkspaceApplicationKey, NSWorkspaceDidActivateApplicationNotification,
    NSWorkspaceDidHideApplicationNotification, NSWorkspaceDidLaunchApplicationNotification,
    NSWorkspaceDidTerminateApplicationNotification, NSWorkspaceDidUnhideApplicationNotification,
};
use objc2_application_services::{AXError, AXObserver, AXUIElement};
use objc2_core_foundation::{CFRetained, CFRunLoop, CFString, kCFRunLoopDefaultMode};
use objc2_foundation::{
    NSData, NSDistributedNotificationCenter, NSNotification, NSNotificationCenter, NSNumber,
    NSObject, NSObjectProtocol, NSPoint, NSRunLoop, NSRunLoopCommonModes, NSString, NSTimer, NSURL,
};
use tabtile_core::shortcut::Shortcut;

use super::{
    Window, focused_window, hotkey, keymap, mainq, numbers, overlay, private, session, tracking,
    update, updater, windows,
};
use crate::{
    Bitmap, Display, Event, Handler, HotkeyError, MenuItem, OverlayModel, SwitcherPolicy,
    TriggerSpec,
};

define_class!(
    // SAFETY: NSObject 没有子类化要求；本类不实现 Drop。
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "TabTileAppTarget"]
    struct AppTarget;

    impl AppTarget {
        /// 菜单命令：tag 即命令 id，目标窗口取菜单打开时记下的前台窗口。
        #[unsafe(method(menuAction:))]
        fn menu_action(&self, sender: &NSMenuItem) {
            let id = sender.tag() as u32;
            let target = MENU_TARGET.with_borrow_mut(Option::take);
            dispatch(Event::Menu { id, target });
        }

        /// 前台应用变化（NSWorkspace 通知）。
        #[unsafe(method(appActivated:))]
        fn app_activated(&self, note: &NSNotification) {
            // SAFETY: NSWorkspaceApplicationKey 是系统常量；值为 NSRunningApplication。
            let app = note
                .userInfo()
                .and_then(|info| info.objectForKey(unsafe { NSWorkspaceApplicationKey }))
                .and_then(|o| o.downcast::<NSRunningApplication>().ok());
            if let Some(app) = app {
                on_front_app(&app);
            }
        }

        /// 检查键盘重连、安全输入与尚未完成的释放。
        #[unsafe(method(functionKeysFired:))]
        fn function_keys_fired(&self, _timer: &NSTimer) {
            super::record::check_function_capture();
            super::function_keys::check_releases();
            refresh_function_keys();
        }

        /// 会话期间窗口变化的合并定时器到点。
        #[unsafe(method(changesFired:))]
        fn changes_fired(&self, _timer: &NSTimer) {
            CHANGES_TIMER.with_borrow_mut(Option::take);
            tracking::changes_due();
        }

        /// 应用退出：清除它的窗口信息缓存与观察者，发出 `AppExited`。
        #[unsafe(method(appTerminated:))]
        fn app_terminated(&self, note: &NSNotification) {
            let Some(pid) = note_app(note).map(|a| a.processIdentifier()) else {
                return;
            };
            windows::forget_pid(pid);
            tracking::forget_pid(pid);
            dispatch(Event::AppExited(pid as u32));
            tracking::note_change();
        }

        /// 应用启动、隐藏、显示：会话中记为窗口变化。
        #[unsafe(method(appsChanged:))]
        fn apps_changed(&self, _note: &NSNotification) {
            tracking::note_change();
        }

        /// 当前 Space 变化：旧的桌面归属与最近焦点作废并在后台刷新。
        #[unsafe(method(spaceChanged:))]
        fn space_changed(&self, _note: &NSNotification) {
            // 先让悬停聚焦作废上一个桌面的查询与切换，再做下面可能要等目标应用响应的读取。
            super::hover::on_space_changed();
            windows::on_space_changed();
            // 旧焦点可能在离开的桌面上：按当前实际焦点重新记录（应用激活通知可能早于 Space 变化通知到达）。
            windows::set_last_focus(focused_key().map(|k| k as u32));
            session::reevaluate();
            super::hyper::reevaluate();
            tracking::note_change();
        }

        /// 显示器配置变化（增减、排列、分辨率或缩放）：会话中按窗口变化合并后发出 `WindowsChanged`，控制器据此核对显示器。
        #[unsafe(method(screensChanged:))]
        fn screens_changed(&self, _note: &NSNotification) {
            tracking::note_change();
        }

        /// 屏幕锁定。
        #[unsafe(method(screenLocked:))]
        fn screen_locked(&self, _note: &NSNotification) {
            super::function_keys::lock(true);
            super::record::check_function_capture();
            refresh_function_keys();
            dispatch(Event::ScreenLocked(true));
        }

        /// 屏幕解锁。
        #[unsafe(method(screenUnlocked:))]
        fn screen_unlocked(&self, _note: &NSNotification) {
            super::function_keys::lock(false);
            refresh_function_keys();
            dispatch(Event::ScreenLocked(false));
        }

        /// 会话定时器到点：userInfo 为 token。
        #[unsafe(method(timerFired:))]
        fn timer_fired(&self, timer: &NSTimer) {
            let Some(token) = timer
                .userInfo()
                .and_then(|o| o.downcast::<NSNumber>().ok())
                .map(|n| n.as_u32())
            else {
                return;
            };
            CONTROL.with_borrow_mut(|c| {
                if let Some(c) = c.as_mut() {
                    c.timers.remove(&token);
                }
            });
            dispatch(Event::Timer(token));
        }
    }

    // SAFETY: NSObjectProtocol 没有安全要求。
    unsafe impl NSObjectProtocol for AppTarget {}

    // SAFETY: 方法签名与 NSMenuDelegate 一致。
    unsafe impl NSMenuDelegate for AppTarget {
        /// 菜单打开前记下当前前台窗口，作为随后菜单命令的目标。
        #[unsafe(method(menuWillOpen:))]
        fn menu_will_open(&self, _menu: &NSMenu) {
            MENU_TARGET.with_borrow_mut(|t| *t = focused_window());
        }
    }

    // SAFETY: 方法签名与 NSApplicationDelegate 一致。
    unsafe impl NSApplicationDelegate for AppTarget {
        /// 已运行时被再次打开（访达、启动台或 `open`）：交给处理者，不让系统另做处理。
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _app: &NSApplication, _visible: bool) -> bool {
            dispatch(Event::Reopen);
            false
        }

        /// 系统发起的退出（注销、关机、退出苹果事件）结束进程前，`run` 之后的清理不会执行：
        /// 在这里撤掉 Hyper Key 的键位映射，免得它留给登录窗口与其他账户。
        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _note: &NSNotification) {
            super::record::end();
            super::function_keys::release();
            super::hyper::release();
        }
    }
);

thread_local! {
    static HANDLER: RefCell<Option<Box<dyn Handler>>> = const { RefCell::new(None) };
    static CONTROL: RefCell<Option<Control>> = const { RefCell::new(None) };
    static MENU_TARGET: RefCell<Option<Window>> = const { RefCell::new(None) };
    static FOCUS_OBSERVER: RefCell<Option<CFRetained<AXObserver>>> = const { RefCell::new(None) };
    /// 事件循环的通知目标（供不经 `Control` 的平台代码设定时器）。
    static TARGET: RefCell<Option<Retained<AppTarget>>> = const { RefCell::new(None) };
    static FUNCTION_TIMER: RefCell<Option<Retained<NSTimer>>> = const { RefCell::new(None) };
    static CHANGES_TIMER: RefCell<Option<Retained<NSTimer>>> = const { RefCell::new(None) };
}

pub(super) fn refresh_function_keys() {
    let active = super::function_keys::reevaluate() || super::record::capturing_function();
    FUNCTION_TIMER.with_borrow_mut(|timer| {
        if !active {
            if let Some(t) = timer.take() {
                t.invalidate();
            }
        } else if timer.is_none() {
            TARGET.with_borrow(|t| {
                let Some(target) = t.as_ref() else { return };
                // SAFETY: 主线程的目标对象实现 functionKeysFired:，失焦或退出时撤销定时器。
                *timer = Some(unsafe {
                    NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                        1.0,
                        target,
                        sel!(functionKeysFired:),
                        None,
                        true,
                    )
                });
            });
        }
    });
}

/// 通知里的 `NSRunningApplication`。
fn note_app(note: &NSNotification) -> Option<Retained<NSRunningApplication>> {
    // SAFETY: NSWorkspaceApplicationKey 是系统常量；值为 NSRunningApplication。
    note.userInfo()
        .and_then(|info| info.objectForKey(unsafe { NSWorkspaceApplicationKey }))
        .and_then(|o| o.downcast::<NSRunningApplication>().ok())
}

/// `ms` 毫秒后调用 `tracking::changes_due`（会话期间窗口变化的合并定时器，归平台所有）。
pub(crate) fn schedule_changes_timer(ms: u32) {
    TARGET.with_borrow(|t| {
        let Some(target) = t.as_ref() else { return };
        // SAFETY: changesFired: 由 target 响应；不重复的定时器触发后自动失效。
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                f64::from(ms) / 1000.0,
                target,
                sel!(changesFired:),
                None,
                false,
            )
        };
        if let Some(old) = CHANGES_TIMER.with_borrow_mut(|slot| slot.replace(timer)) {
            old.invalidate();
        }
    });
}

/// 取消待发的合并定时器。
pub(crate) fn cancel_changes_timer() {
    if let Some(t) = CHANGES_TIMER.with_borrow_mut(Option::take) {
        t.invalidate();
    }
}

/// 交给事件处理者使用的平台控制接口。
pub struct Control {
    hotkeys: Vec<usize>,
    item: Retained<NSStatusItem>,
    target: Retained<AppTarget>,
    timers: HashMap<u32, Retained<NSTimer>>,
    quit: bool,
}

impl Control {
    /// 注册全局快捷键；Carbon 注册失败时返回 `Occupied`。
    pub fn register_hotkey(&mut self, id: u32, sc: &Shortcut) -> Result<(), HotkeyError> {
        let code = keymap::carbon_keycode(sc.key).ok_or(HotkeyError::UnsupportedKey)?;
        match hotkey::register(id, code, keymap::carbon_mods(sc.mods)) {
            Ok(handle) => {
                self.hotkeys.push(handle);
                Ok(())
            }
            Err(status) => {
                log::warn!("RegisterEventHotKey({sc}) 失败：OSStatus {status}");
                Err(HotkeyError::Occupied)
            }
        }
    }

    /// 注销本程序注册的全部快捷键。
    pub fn unregister_all_hotkeys(&mut self) {
        for handle in self.hotkeys.drain(..) {
            hotkey::unregister(handle);
        }
    }

    /// 重建菜单栏菜单。条目文字中的 `\t`（快捷键提示）在 macOS 上显示为空格。
    /// 开始录制快捷键：下一次按下的非修饰键连同修饰键以 `Event::Recorded { token, .. }` 送回（至多一次）。
    /// 已在录制时先结束旧的；没有辅助功能权限时返回错误。
    pub fn begin_recording(&mut self, token: u32) -> Result<(), crate::PlatformError> {
        super::record::begin(token, false)
    }

    /// 只在设置窗口前台把键盘顶行临时还原为 F 键，通过 Recorded 或 ExtendedFunctionRecorded 回报一次按键。
    /// 录制取消、超时或失焦时撤销本次映射，调用者不应将结果注册为全局快捷键。
    pub fn begin_function_recording(&mut self, token: u32) -> Result<(), crate::PlatformError> {
        super::record::begin(token, true)
    }

    /// 结束录制；没有在录制时什么也不做。
    pub fn end_recording(&mut self) {
        super::record::end();
    }

    /// 显示或隐藏菜单栏图标；与当前状态相同时不做事。
    pub fn set_menu_icon_visible(&mut self, visible: bool) {
        if self.item.isVisible() == visible {
            return;
        }
        self.item.setVisible(visible);
        log::info!("menu: icon visible={visible}");
    }

    pub fn set_menu(&mut self, items: &[MenuItem]) {
        let mtm = MainThreadMarker::from(&*self.target);
        let menu = build_menu(mtm, items, &self.target);
        menu.setDelegate(Some(ProtocolObject::from_ref(&*self.target)));
        self.item.setMenu(Some(&menu));
    }

    /// 提示用户。macOS 上只写日志。
    pub fn notify(&mut self, body: &str) {
        log::info!("提示：{body}");
    }

    /// 新版本通知：交给通知中心返回 `Pending`，授权与提交的结果以 `Event::UpdateNoticeDone` 送回；
    /// 不在应用包内运行时返回 `Failed`。点通知时带回备用发布页 `url`。
    pub fn notify_update(&mut self, body: &str, url: &str) -> crate::Notice {
        update::post_update_notice(body, url)
    }

    /// 打开更新窗口，启动失败时返回原因。Sparkle 跟随系统语言，不使用传入的界面语言。
    pub fn show_updater(&mut self, _lang: tabtile_core::i18n::Lang) -> Result<(), String> {
        updater::show(MainThreadMarker::from(&*self.target))
    }

    /// 请求退出事件循环（当前事件处理完后生效）。
    pub fn quit(&mut self) {
        self.quit = true;
    }

    /// `ms` 毫秒后发出一次 `Event::Timer(token)`；同一 token 再次调用时替换原定时器。`token` 取 `1..=0xFF`。
    /// 使用通用模式，模态提示与菜单跟踪期间仍能触发切换器的延迟显示和读取超时。
    pub fn after(&mut self, ms: u32, token: u32) {
        if !crate::timer_token_ok(token) {
            return;
        }
        self.cancel(token);
        let info = NSNumber::new_u32(token);
        // SAFETY: timerFired: 由 target 响应；userInfo 为 NSNumber；不重复的定时器触发后自动失效。
        let timer = unsafe {
            NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                f64::from(ms) / 1000.0,
                &self.target,
                sel!(timerFired:),
                Some(&info),
                false,
            )
        };
        // SAFETY: Control 在主线程使用，定时器尚未调度，NSRunLoopCommonModes 为系统常量。
        unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
        self.timers.insert(token, timer);
    }

    /// 取消 `after` 设置、尚未到点的定时器；没有时什么也不做。
    pub fn cancel(&mut self, token: u32) {
        if let Some(t) = self.timers.remove(&token) {
            t.invalidate();
        }
    }

    /// 显示或更新切换器浮层；返回“已可见”时刻（`now_ms` 时钟），失败时为 None。
    pub fn show_overlay(
        &mut self,
        model: &OverlayModel,
        icons: &[Option<Arc<Bitmap>>],
    ) -> Option<u64> {
        overlay::show(model, icons)
    }

    /// 隐藏切换器浮层并移除浮层外点击的监听。
    pub fn hide_overlay(&mut self) {
        overlay::hide();
    }

    /// 在每块屏可用区域的左上角显示大号编号：`displays` 的第 i 块显示 i + 1；再次调用整体替换。
    pub fn show_display_numbers(&mut self, displays: &[Display]) {
        numbers::show(displays);
    }

    /// 隐藏全部编号角标。
    pub fn hide_display_numbers(&mut self) {
        numbers::hide();
    }

    /// 开始或补充会话期间的窗口变化跟踪：为尚未订阅的进程建观察者。
    pub fn track_changes(&mut self, pids: &[u32]) {
        let pids: Vec<i32> = pids.iter().map(|p| *p as i32).collect();
        tracking::start_change_tracking(&pids);
    }

    /// 结束切换器会话：停用会话按键拦截，停止窗口变化跟踪。
    pub fn end_session(&mut self) {
        session::end_session();
    }

    /// 注册 `plan_triggers` 给出的切换器组合，按同样的顺序返回结果；含 ⌘Tab 时接管系统符号热键。
    pub fn set_switcher_hotkeys(
        &mut self,
        triggers: &[TriggerSpec],
    ) -> Vec<Result<(), HotkeyError>> {
        session::set_hotkeys(triggers)
    }

    /// 设置切换器的拦截策略（是否启用、例外应用）。
    /// 设置鼠标拖动窗口的策略；`None` 为不启用。
    pub fn set_drag_policy(&mut self, policy: Option<crate::DragPolicy>) {
        crate::log_drag_policy(policy.as_ref());
        super::drag::set_policy(policy);
    }

    /// 设置 Hyper Key 的拦截策略；`None` 为关闭，返回 true。`Some` 时返回 ✦ 快捷键是否交给拦截层处理（拦截层
    /// 没在运行或键位映射没写成时为 false）：为 false 时调用方把 ✦ 快捷键照常注册为系统热键。
    pub fn set_hyper_policy(&mut self, policy: Option<crate::HyperPolicy>) -> bool {
        log::info!(
            "hyper: policy {}",
            policy.as_ref().map_or("off".into(), |p| format!(
                "key={} tap_caps_lock={} hotkeys={}",
                p.key.name(),
                p.tap_caps_lock,
                p.hotkeys.len()
            ))
        );
        if policy.is_some() && !super::function_keys::release() {
            return false;
        }
        super::hyper::set_policy(policy)
    }

    /// 规则为空时撤销本进程的键盘映射。仅在主线程更新。
    pub fn set_function_keys(&mut self, rules: &[tabtile_core::function_keys::Rule]) {
        super::function_keys::configure(rules);
        refresh_function_keys();
    }

    pub fn set_switcher_policy(&mut self, policy: &SwitcherPolicy) {
        session::set_policy(policy);
    }

    /// 设置鼠标悬停聚焦的策略；`None` 为不启用。
    pub fn set_hover_focus_policy(&mut self, policy: Option<crate::HoverFocusSettings>) {
        crate::log_hover_policy(policy.as_ref());
        super::hover::set_policy(policy);
    }
}

/// 按条目树构建 NSMenu；命令条目的 tag 为命令 id、动作发往 `target`。
fn build_menu(mtm: MainThreadMarker, items: &[MenuItem], target: &AppTarget) -> Retained<NSMenu> {
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    for it in items {
        match it {
            MenuItem::Separator => menu.addItem(&NSMenuItem::separatorItem(mtm)),
            MenuItem::Command {
                id,
                label,
                enabled,
                key,
            } => {
                let title = NSString::from_str(&label.replace('\t', "    "));
                let key = key.map(String::from).unwrap_or_default();
                // SAFETY: menuAction: 由 AppTarget 响应。
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        &title,
                        Some(sel!(menuAction:)),
                        &NSString::from_str(&key),
                    )
                };
                // SAFETY: target 在菜单存在期间由 Control 持有。
                unsafe { item.setTarget(Some(target)) };
                item.setTag(*id as isize);
                item.setEnabled(*enabled);
                menu.addItem(&item);
            }
            MenuItem::Submenu { label, items } => {
                let item = NSMenuItem::new(mtm);
                let title = NSString::from_str(label);
                item.setTitle(&title);
                let sub = build_menu(mtm, items, target);
                sub.setTitle(&title);
                item.setSubmenu(Some(&sub));
                menu.addItem(&item);
            }
        }
    }
    menu
}

/// 把事件交给处理者。处理过程中又收到的事件（不应发生）会被丢弃并记日志。
pub(crate) fn dispatch(event: Event) {
    let Some(mut handler) = HANDLER.with_borrow_mut(Option::take) else {
        log::warn!("事件处理中又收到事件，已丢弃：{event:?}");
        return;
    };
    let quit = CONTROL.with_borrow_mut(|c| {
        let c = c.as_mut()?;
        handler.handle(event, c);
        Some(c.quit)
    });
    HANDLER.with_borrow_mut(|slot| *slot = Some(handler));
    if quit == Some(true) {
        stop_app();
    }
}

/// 停止 NSApplication 运行循环，并投递一个空事件唤醒它，使 `run()` 返回。
fn stop_app() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    app.stop(None);
    let event = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
        NSEventType::ApplicationDefined,
        NSPoint::new(0.0, 0.0),
        NSEventModifierFlags::empty(),
        0.0,
        0,
        None,
        0,
        0,
        0,
    );
    if let Some(event) = event {
        app.postEvent_atStart(&event, true);
    }
}

/// 前台应用变化：发出 `ForegroundApp`，改为观察新应用的焦点窗口，并发出当前的 `FocusChanged`。
fn on_front_app(app: &NSRunningApplication) {
    let bundle = app
        .bundleIdentifier()
        .map(|s| s.to_string())
        .unwrap_or_default();
    dispatch(Event::ForegroundApp(bundle));
    refresh_function_keys();
    let pid = app.processIdentifier();
    super::hover::on_focus_changed(Some(pid), None);
    if !observe_focus(pid) {
        retry_observe(pid, OBSERVE_RETRIES);
    }
    let key = focused_key();
    windows::set_last_focus(key.map(|k| k as u32));
    session::reevaluate();
    super::hyper::reevaluate();
    dispatch(Event::FocusChanged(key));
}

/// 当前焦点窗口的窗口号。
fn focused_key() -> Option<u64> {
    focused_window()
        .and_then(|w| private::window_id(&w.element))
        .map(u64::from)
}

unsafe extern "C-unwind" fn on_focus_changed(
    _obs: NonNull<AXObserver>,
    element: NonNull<AXUIElement>,
    _note: NonNull<CFString>,
    _refcon: *mut c_void,
) {
    // SAFETY: element 由 AX 在回调期间提供。
    let key = private::window_id(unsafe { element.as_ref() }).map(u64::from);
    windows::set_last_focus(key.map(|k| k as u32));
    session::reevaluate();
    super::hyper::reevaluate();
    super::hover::on_focus_changed(None, key.map(|k| k as u32));
    dispatch(Event::FocusChanged(key));
}

/// 焦点通知注册失败后的重试间隔（毫秒）与最多次数。新启动的应用在辅助功能接口就绪前注册会失败
/// （实测计算器、国际象棋返回 -25204），之后它的窗口出现也收不到通知，一直没有最近使用记录；通常 2 秒内就绪。
const OBSERVE_RETRY_MS: u64 = 200;
const OBSERVE_RETRIES: u32 = 10;

/// 注册焦点通知失败后，只要该应用仍在前台，就每隔 `OBSERVE_RETRY_MS` 重试一次，最多 `left` 次。
/// 注册成功后补读一次焦点窗口：窗口可能在重试期间已经出现，不会再有通知。前台换成别的应用后停止，
/// 免得替换掉那个应用的观察者。
fn retry_observe(pid: i32, left: u32) {
    mainq::after(OBSERVE_RETRY_MS, move || {
        let front = NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .map(|a| a.processIdentifier());
        if front != Some(pid) {
            return;
        }
        if !observe_focus(pid) {
            if left > 1 {
                retry_observe(pid, left - 1);
            }
            return;
        }
        let key = focused_key();
        if key.is_some() {
            windows::set_last_focus(key.map(|k| k as u32));
            session::reevaluate();
            super::hyper::reevaluate();
            dispatch(Event::FocusChanged(key));
        }
    });
}

/// 为指定进程建立 `AXFocusedWindowChanged` 观察者，替换上一个应用的观察者。
/// 创建或注册通知失败时不保留观察者，返回 false。
fn observe_focus(pid: i32) -> bool {
    let Some(main) = CFRunLoop::main() else {
        return false;
    };
    // SAFETY: kCFRunLoopDefaultMode 是系统常量。
    let mode = unsafe { kCFRunLoopDefaultMode };
    FOCUS_OBSERVER.with_borrow_mut(|slot| {
        if let Some(old) = slot.take() {
            // SAFETY: 取回该观察者自己的运行循环源。
            main.remove_source(Some(&*unsafe { old.run_loop_source() }), mode);
        }
        let mut raw: *mut AXObserver = null_mut();
        // SAFETY: 回调为静态函数，输出指针有效。
        if unsafe { AXObserver::create(pid, Some(on_focus_changed), NonNull::from(&mut raw)) }
            != AXError::Success
        {
            return false;
        }
        // SAFETY: 创建成功时 raw 为 +1 引用。
        let Some(observer) = NonNull::new(raw).map(|p| unsafe { CFRetained::from_raw(p) }) else {
            return false;
        };
        // SAFETY: 应用元素与通知名有效；不需要 refcon；运行循环源属于该观察者。
        unsafe {
            let app = AXUIElement::new_application(pid);
            if observer.add_notification(
                &app,
                &CFString::from_str("AXFocusedWindowChanged"),
                null_mut(),
            ) != AXError::Success
            {
                return false;
            }
            main.add_source(Some(&*observer.run_loop_source()), mode);
        }
        *slot = Some(observer);
        true
    })
}

/// 菜单栏图标：`assets/icons/MenuTemplate@2x.png`（36px）按 18pt 显示，设为模板图，由系统按菜单栏深浅着色。
/// PNG 编进二进制；解码失败时返回 None，调用方改显示文字。
fn menu_bar_image() -> Option<Retained<NSImage>> {
    const PNG: &[u8] = include_bytes!("../../../../assets/icons/MenuTemplate@2x.png");
    let data = NSData::with_bytes(PNG);
    let image = NSImage::initWithData(NSImage::alloc(), &data)?;
    image.setSize(objc2_foundation::NSSize::new(18.0, 18.0));
    image.setTemplate(true);
    Some(image)
}

/// 运行事件循环直到处理者调用 `Control::quit`。必须在主线程调用。
///
/// 进入循环前依次发出当前的 `ForegroundApp`、`FocusChanged` 与 `Started`。
pub fn run(handler: Box<dyn Handler>) {
    let mtm = MainThreadMarker::new().expect("run() 必须在主线程调用");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    // SAFETY: AppTarget 继承 NSObject，init 即可。
    let target: Retained<AppTarget> = unsafe { msg_send![AppTarget::alloc(mtm), init] };
    app.setDelegate(Some(ProtocolObject::from_ref(&*target)));
    // 启动完成前装好通知代理，以便接收上次运行留下的新版本通知的点击。
    update::install_notice_delegate();
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
    if let Some(button) = item.button(mtm) {
        match menu_bar_image() {
            Some(image) => button.setImage(Some(&image)),
            None => button.setTitle(&NSString::from_str("TT")),
        }
    }
    let workspace = NSWorkspace::sharedWorkspace();
    let distributed = NSDistributedNotificationCenter::defaultCenter();
    // SAFETY: 这些选择器都由 target 响应；通知名为系统常量或固定字符串；退出前移除观察者。
    unsafe {
        let center = workspace.notificationCenter();
        for (sel, name) in [
            (
                sel!(appActivated:),
                NSWorkspaceDidActivateApplicationNotification,
            ),
            (
                sel!(appTerminated:),
                NSWorkspaceDidTerminateApplicationNotification,
            ),
            (
                sel!(appsChanged:),
                NSWorkspaceDidLaunchApplicationNotification,
            ),
            (
                sel!(appsChanged:),
                NSWorkspaceDidHideApplicationNotification,
            ),
            (
                sel!(appsChanged:),
                NSWorkspaceDidUnhideApplicationNotification,
            ),
            (
                sel!(spaceChanged:),
                NSWorkspaceActiveSpaceDidChangeNotification,
            ),
        ] {
            center.addObserver_selector_name_object(&target, sel, Some(name), None);
        }
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            &target,
            sel!(screensChanged:),
            Some(NSApplicationDidChangeScreenParametersNotification),
            None,
        );
        for (sel, name) in [
            (sel!(screenLocked:), "com.apple.screenIsLocked"),
            (sel!(screenUnlocked:), "com.apple.screenIsUnlocked"),
        ] {
            distributed.addObserver_selector_name_object(
                &target,
                sel,
                Some(&NSString::from_str(name)),
                None,
            );
        }
    }
    TARGET.with_borrow_mut(|t| *t = Some(target.clone()));
    CONTROL.with_borrow_mut(|c| {
        *c = Some(Control {
            hotkeys: Vec::new(),
            item,
            target: target.clone(),
            timers: HashMap::new(),
            quit: false,
        })
    });
    HANDLER.with_borrow_mut(|h| *h = Some(handler));
    if let Some(front) = workspace.frontmostApplication() {
        on_front_app(&front);
    }
    windows::refresh_regular_apps();
    overlay::prewarm();
    if super::function_keys::release() {
        super::hyper::recover();
    } else {
        refresh_function_keys();
    }
    dispatch(Event::Started);
    if !CONTROL.with_borrow(|c| c.as_ref().is_some_and(|c| c.quit)) {
        app.run();
    }
    CONTROL.with_borrow_mut(|c| {
        if let Some(c) = c.as_mut() {
            c.unregister_all_hotkeys();
            for (_, t) in c.timers.drain() {
                t.invalidate();
            }
        }
        *c = None;
    });
    super::record::end();
    session::release_all();
    if let Some(t) = FUNCTION_TIMER.with_borrow_mut(Option::take) {
        t.invalidate();
    }
    super::function_keys::release();
    super::hyper::release();
    // SAFETY: 移除本函数添加的观察者。
    unsafe {
        workspace.notificationCenter().removeObserver(&target);
        distributed.removeObserver(&target);
        NSNotificationCenter::defaultCenter().removeObserver(&target);
    }
    TARGET.with_borrow_mut(|t| *t = None);
    HANDLER.with_borrow_mut(|h| *h = None);
    FOCUS_OBSERVER.with_borrow_mut(|o| *o = None);
}

/// 用系统默认方式打开目录或文件。
pub fn open_path(path: &Path) {
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    NSWorkspace::sharedWorkspace().openURL(&url);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_bar_image_is_18pt_template() {
        let image = menu_bar_image().expect("内嵌的菜单栏 PNG 应能解码");
        let size = image.size();
        assert_eq!((size.width, size.height), (18.0, 18.0));
        assert!(image.isTemplate());
    }
}
