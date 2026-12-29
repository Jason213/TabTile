//! Windows 事件循环：隐藏主窗口、`RegisterHotKey`、托盘菜单、前台窗口跟踪（钩子加定时检查）、键盘布局变化与会话定时器。

use std::cell::{Cell, RefCell};
use std::path::Path;

use tabtile_core::shortcut::Shortcut;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::HKL;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
    RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIN_BALLOONUSERCLICK, NOTIFYICONDATAW, Shell_NotifyIconW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, EVENT_SYSTEM_DESKTOPSWITCH, EVENT_SYSTEM_FOREGROUND, GetCursorPos,
    GetForegroundWindow, GetMessageW, HMENU, IDI_APPLICATION, IsWindow, KillTimer, LoadIconW,
    MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SW_SHOWNORMAL, SetForegroundWindow, SetTimer,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WINDOW_STYLE,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WM_DISPLAYCHANGE, WM_HOTKEY, WM_INPUT,
    WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WM_TIMER, WM_WTSSESSION_CHANGE, WNDCLASSW,
    WS_EX_TOOLWINDOW, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
};
use windows::core::{HSTRING, PCWSTR, w};

use super::foreground::ForegroundHistory;
use super::{
    Window, altgr, class_name, exe_name, hookrt, keymap, layout_target, numbers, overlay,
    process_id, rawinput, snapshot, updater,
};
use crate::{
    Bitmap, Display, Event, Handler, HotkeyError, MenuItem, OverlayModel, SwitcherPolicy,
    TriggerSpec,
};
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};

/// 托盘图标的回调消息。
const WM_TRAY: u32 = WM_APP + 1;
/// 前台可能变化（由钩子回调投递）。
const WM_FOREGROUND: u32 = WM_APP + 2;
/// 处理事件期间到点的会话定时器：重新投递，回到主循环再发出（见 `busy`）；wparam 为 token。
const WM_SESSION_TIMER: u32 = WM_APP + 3;
/// 在主线程执行后台线程交来的任务；lparam 为 `post_job` 装箱的闭包。
const WM_RUN_JOB: u32 = WM_APP + 4;
/// 输入桌面切换了（由钩子回调投递）：管理员授权框、锁屏等安全桌面出现或离开。`WM_APP + 5` 已被原始输入占用。
const WM_DESKTOP_SWITCH: u32 = WM_APP + 6;
/// 隐藏主窗口的句柄，供其他线程投递任务（主线程之外读不到 thread_local 的 `MAIN`）。
static MAIN_HWND: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// 定时检查前台窗口的计时器 id 与间隔。
const FOREGROUND_TIMER: usize = 1;
const FOREGROUND_POLL_MS: u32 = 250;
/// 会话定时器的原生 id 为 `SESSION_TIMER_BASE + token`（`0x101..=0x1FF`），避开前台检查的 id 1。
const SESSION_TIMER_BASE: usize = 0x100;

thread_local! {
    static HANDLER: RefCell<Option<Box<dyn Handler>>> = const { RefCell::new(None) };
    static CONTROL: RefCell<Option<Control>> = const { RefCell::new(None) };
    static HISTORY: RefCell<ForegroundHistory> = RefCell::new(ForegroundHistory::new());
    static LAST_APP: RefCell<String> = const { RefCell::new(String::new()) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    /// 托盘图标是否应显示；Explorer 重建托盘时按它决定是否重新添加。
    static TRAY_VISIBLE: Cell<bool> = const { Cell::new(true) };
    /// 最近一次新版本气泡对应的备用发布页，点击时取走，发普通提示气泡时清空。
    static BALLOON_URL: RefCell<Option<String>> = const { RefCell::new(None) };
    static MAIN: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    static LAST_FG: Cell<usize> = const { Cell::new(0) };
}

/// 是否正在处理事件（处理者已被 `dispatch` 取走）。
///
/// 处理事件时调整其他进程的窗口会等待对方处理同步消息，这期间本线程可能收到钩子回调或托盘的同步消息；
/// 此时不能再借用 `CONTROL`（会在回调里 panic 并中止进程），要投递到消息队列，回到主循环再处理。
pub(crate) fn busy() -> bool {
    HANDLER.with_borrow(Option::is_none)
}

/// 交给事件处理者使用的平台控制接口。
pub struct Control {
    hwnd: HWND,
    hotkeys: Vec<i32>,
    hkl: HKL,
    menu: Vec<MenuItem>,
    quit: bool,
}

impl Control {
    /// 注册全局快捷键：先检测 AltGr 冲突，再按当前键盘布局换算虚拟键码后 `RegisterHotKey`。
    pub fn register_hotkey(&mut self, id: u32, sc: &Shortcut) -> Result<(), HotkeyError> {
        let m = sc.mods;
        if m.ctrl
            && m.alt
            && !m.cmd
            && keymap::fixed_vk(sc.key).is_none()
            && let Some(desc) = altgr::conflict(sc.key, m.shift)
        {
            return Err(HotkeyError::AltGr(desc));
        }
        let mut mods = MOD_NOREPEAT;
        for (on, bit) in [
            (m.ctrl, MOD_CONTROL),
            (m.alt, MOD_ALT),
            (m.shift, MOD_SHIFT),
            (m.cmd, MOD_WIN),
        ] {
            if on {
                mods |= bit;
            }
        }
        let vk = keymap::vk_for(sc.key, self.hkl);
        // SAFETY: 热键注册到本线程创建的隐藏主窗口。
        match unsafe {
            RegisterHotKey(
                Some(self.hwnd),
                id as i32,
                HOT_KEY_MODIFIERS(mods.0),
                u32::from(vk),
            )
        } {
            Ok(()) => {
                self.hotkeys.push(id as i32);
                Ok(())
            }
            Err(e) => {
                log::warn!("RegisterHotKey({sc}) 失败：{e}");
                Err(HotkeyError::Occupied)
            }
        }
    }

    /// 注销本程序注册的全部快捷键。
    pub fn unregister_all_hotkeys(&mut self) {
        for id in self.hotkeys.drain(..) {
            // SAFETY: 注销本窗口注册过的热键。
            let _ = unsafe { UnregisterHotKey(Some(self.hwnd), id) };
        }
    }

    /// 设置托盘菜单内容（点击托盘图标时构建）。
    /// 开始录制快捷键：下一次按下的非修饰键连同修饰键以 `Event::Recorded { token, .. }` 送回（至多一次）。
    /// 已在录制时以新 token 继续；键盘钩子不可用时返回错误。
    pub fn begin_recording(&mut self, token: u32) -> Result<(), crate::PlatformError> {
        super::hookrt::begin_record(token)
    }

    /// 结束录制；没有在录制时什么也不做。
    pub fn end_recording(&mut self) {
        super::hookrt::end_record();
    }

    /// 显示或隐藏托盘图标；与当前状态相同时不做事。
    pub fn set_menu_icon_visible(&mut self, visible: bool) {
        if TRAY_VISIBLE.get() == visible {
            return;
        }
        TRAY_VISIBLE.set(visible);
        if visible {
            add_tray(self.hwnd);
        } else {
            // SAFETY: 删除本窗口的托盘图标。
            let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &tray_data(self.hwnd)) };
        }
        log::info!("menu: icon visible={visible}");
    }

    pub fn set_menu(&mut self, items: &[MenuItem]) {
        self.menu = items.to_vec();
    }

    /// 托盘气泡提示；点它不打开任何网址。
    pub fn notify(&mut self, body: &str) {
        BALLOON_URL.with_borrow_mut(|u| *u = None);
        self.balloon(body);
    }

    /// 新版本通知：托盘图标隐藏或气泡没发出去（如资源管理器正在重建托盘）时返回 `Failed`；
    /// 发出后返回 `Shown`，点击时将备用发布页 `url` 交给常驻程序。
    pub fn notify_update(&mut self, body: &str, url: &str) -> crate::Notice {
        if !TRAY_VISIBLE.get() || !self.balloon(body) {
            return crate::Notice::Failed;
        }
        BALLOON_URL.with_borrow_mut(|u| *u = Some(url.to_owned()));
        crate::Notice::Shown
    }

    /// 请求显示更新窗口，首次加载时使用界面语言，启动失败则返回原因。
    pub fn show_updater(&mut self, lang: tabtile_core::i18n::Lang) -> Result<(), String> {
        updater::show(lang)
    }

    /// 在托盘图标上弹出气泡，返回系统是否接受。
    fn balloon(&mut self, body: &str) -> bool {
        let mut data = tray_data(self.hwnd);
        data.uFlags = NIF_INFO;
        copy_wide(&mut data.szInfoTitle, "TabTile");
        copy_wide(&mut data.szInfo, body);
        data.dwInfoFlags = NIIF_INFO;
        // SAFETY: data 为有效的托盘数据。
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool()
    }

    /// 请求退出事件循环（当前事件处理完后生效）。
    pub fn quit(&mut self) {
        self.quit = true;
    }

    /// `ms` 毫秒后发出一次 `Event::Timer(token)`；同一 token 再次调用时替换原定时器。`token` 取 `1..=0xFF`。
    pub fn after(&mut self, ms: u32, token: u32) {
        if crate::timer_token_ok(token) {
            // SAFETY: 定时器挂在本线程的隐藏主窗口上；同 id 再次设置即替换。
            unsafe {
                SetTimer(
                    Some(self.hwnd),
                    SESSION_TIMER_BASE + token as usize,
                    ms,
                    None,
                )
            };
        }
    }

    /// 取消 `after` 设置、尚未到点的定时器；没有时什么也不做。
    pub fn cancel(&mut self, token: u32) {
        if crate::timer_token_ok(token) {
            // SAFETY: 取消本窗口的定时器；不存在时调用失败，忽略。
            let _ = unsafe { KillTimer(Some(self.hwnd), SESSION_TIMER_BASE + token as usize) };
        }
    }

    /// 开始会话期间的窗口变化跟踪（全局 WinEvent 钩子，忽略 `pids`）；重复调用时不重复安装。
    pub fn track_changes(&mut self, _pids: &[u32]) {
        snapshot::start_change_tracking();
    }

    /// 结束切换器会话：键盘钩子不再按会话吞键，停止窗口变化跟踪。
    pub fn end_session(&mut self) {
        hookrt::end_session();
        snapshot::stop_change_tracking();
    }

    /// 设置 `plan_triggers` 给出的切换器组合，按同样的顺序返回结果；首次调用时启动键盘钩子线程与健康检查。
    /// 低级键盘钩子不与其他程序争用组合，失败只有 AltGr 冲突与钩子安装失败两种。
    pub fn set_switcher_hotkeys(
        &mut self,
        triggers: &[TriggerSpec],
    ) -> Vec<Result<(), HotkeyError>> {
        let results: Vec<Result<(), HotkeyError>> = triggers
            .iter()
            .map(|t| {
                let m = t.shortcut.mods;
                match altgr::conflict(t.shortcut.key, m.shift) {
                    Some(desc)
                        if m.ctrl
                            && m.alt
                            && !m.cmd
                            && keymap::fixed_vk(t.shortcut.key).is_none() =>
                    {
                        Err(HotkeyError::AltGr(desc))
                    }
                    _ => Ok(()),
                }
            })
            .collect();
        let accepted = triggers
            .iter()
            .zip(&results)
            .filter(|(_, r)| r.is_ok())
            .map(|(t, _)| *t)
            .collect();
        if hookrt::set_triggers(accepted) {
            results
        } else {
            results
                .into_iter()
                .map(|r| {
                    r.and(Err(HotkeyError::Unavailable(
                        tabtile_core::i18n::HOOK_FAILED,
                    )))
                })
                .collect()
        }
    }

    /// 显示或更新切换器浮层；返回已可见时刻（`now_ms` 时钟），失败时为 None。首次显示时开始监听面板外的点击。
    pub fn show_overlay(
        &mut self,
        model: &OverlayModel,
        icons: &[Option<std::sync::Arc<Bitmap>>],
    ) -> Option<u64> {
        overlay::show(model, icons)
    }

    /// 隐藏切换器浮层，释放绘制表面并停止面板外点击的监听。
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

    /// 设置切换器的拦截策略（是否启用、例外应用）；钩子下次遇到触发组合时按新的例外表判定前台应用。
    /// 设置鼠标拖动窗口的策略；`None` 为不启用。
    pub fn set_drag_policy(&mut self, policy: Option<crate::DragPolicy>) {
        crate::log_drag_policy(policy.as_ref());
        if policy.is_none() {
            super::drag::abort();
        }
        hookrt::set_drag_policy(policy);
    }

    /// 设置 Hyper Key 的拦截策略；`None` 为关闭，返回 true。`Some` 时返回拦截层是否在运行：
    /// 为 false 时调用方把 ✦ 快捷键照常注册为系统热键。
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
        super::hyper::set_policy(policy)
    }

    pub fn set_switcher_policy(&mut self, policy: &SwitcherPolicy) {
        hookrt::set_policy(policy.enabled, policy.exceptions.clone());
    }

    /// 设置鼠标悬停聚焦的策略；`None` 为不启用。
    pub fn set_hover_focus_policy(&mut self, policy: Option<crate::HoverFocusSettings>) {
        crate::log_hover_policy(policy.as_ref());
        super::hover::set_policy(policy);
    }
}

/// 隐藏主窗口的句柄（未运行时为 0），可在任意线程读取。
pub(crate) fn main_hwnd() -> usize {
    MAIN_HWND.load(std::sync::atomic::Ordering::SeqCst)
}

type Job = Box<dyn FnOnce() + Send>;

/// 后台线程交给主线程的任务（带序号，投递失败时按序号撤回）。窗口消息只用来唤醒主线程，参数不携带任务：
/// 任何进程都能向本窗口投递同号消息，不能把消息参数当作本进程的内存。
static JOBS: std::sync::Mutex<std::collections::VecDeque<(u64, Job)>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());
static JOB_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 把任务交给主线程执行（可在任意线程调用）。主窗口不存在，或唤醒消息投递失败（消息队列已满）且任务仍在队列里时，
/// 撤回任务并返回 false；任务已被先前的唤醒取走执行时返回 true。
pub(crate) fn post_job(f: impl FnOnce() + Send + 'static) -> bool {
    let hwnd = MAIN_HWND.load(std::sync::atomic::Ordering::SeqCst);
    if hwnd == 0 {
        return false;
    }
    let seq = JOB_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let jobs = || JOBS.lock().unwrap_or_else(|e| e.into_inner());
    jobs().push_back((seq, Box::new(f)));
    // SAFETY: 向主窗口投递不带参数的唤醒消息。
    let woke =
        unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), WM_RUN_JOB, WPARAM(0), LPARAM(0)) }
            .is_ok();
    if woke {
        return true;
    }
    let mut q = jobs();
    let queued = q.len();
    q.retain(|(s, _)| *s != seq);
    q.len() == queued
}

/// 主线程依次执行队列里的全部任务（每个任务执行时不持有队列锁）。
fn run_jobs() {
    loop {
        let next = JOBS.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
        match next {
            Some((_, job)) => job(),
            None => break,
        }
    }
}

/// 在主窗口上设置一个原生定时器（平台自有的 id，如窗口变化合并）。
pub(crate) fn set_native_timer(id: usize, ms: u32) {
    // SAFETY: 定时器挂在本线程的隐藏主窗口上。
    unsafe { SetTimer(Some(MAIN.get()), id, ms, None) };
}

/// 取消主窗口上的原生定时器。
pub(crate) fn kill_native_timer(id: usize) {
    // SAFETY: 取消本窗口的定时器；不存在时调用失败，忽略。
    let _ = unsafe { KillTimer(Some(MAIN.get()), id) };
}

/// 会话定时器到点：只触发一次，因此先 `KillTimer`；处理事件期间到点时投递 `WM_SESSION_TIMER`，回到主循环再发出。
fn on_session_timer(hwnd: HWND, token: u32) {
    // SAFETY: 取消本窗口已到点的定时器。
    let _ = unsafe { KillTimer(Some(hwnd), SESSION_TIMER_BASE + token as usize) };
    if busy() {
        // SAFETY: 向本线程的隐藏主窗口投递消息。
        let _ = unsafe {
            PostMessageW(
                Some(hwnd),
                WM_SESSION_TIMER,
                WPARAM(token as usize),
                LPARAM(0),
            )
        };
    } else {
        dispatch(Event::Timer(token));
    }
}

/// 把字符串复制进定长 UTF-16 缓冲区（截断并保留结尾 0）。
fn copy_wide<const N: usize>(dst: &mut [u16; N], text: &str) {
    for (d, s) in dst
        .iter_mut()
        .zip(text.encode_utf16().take(N - 1).chain(std::iter::once(0)))
    {
        *d = s;
    }
}

/// 托盘图标的基本数据。
fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    }
}

/// 托盘用的应用图标：取本程序 exe 里资源 ID 为 1 的图标（tabtile.exe 由 `crates/app/build.rs` 编入），按系统小图标尺寸加载；
/// 没有这个资源时（例如测试程序）用系统默认应用图标。
fn app_icon() -> windows::Win32::UI::WindowsAndMessaging::HICON {
    use windows::Win32::Foundation::HINSTANCE;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, HICON, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW, SM_CXSMICON, SM_CYSMICON,
    };
    // SAFETY: 资源 ID 按 MAKEINTRESOURCE 约定作为 PCWSTR 传入；只读加载本进程模块里的资源。
    let own = unsafe {
        let module = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
        LoadImageW(
            module,
            PCWSTR(std::ptr::without_provenance(1)),
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_DEFAULTCOLOR,
        )
    };
    match own {
        Ok(h) => HICON(h.0),
        // SAFETY: 加载系统默认应用图标。
        Err(_) => unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default(),
    }
}

/// 添加托盘图标。
fn add_tray(hwnd: HWND) {
    let mut data = tray_data(hwnd);
    data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    data.uCallbackMessage = WM_TRAY;
    data.hIcon = app_icon();
    copy_wide(&mut data.szTip, "TabTile");
    // SAFETY: data 为有效的托盘数据。
    let _ = unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
}

/// 把事件交给处理者；处理者请求退出时投递 WM_QUIT。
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
        // SAFETY: 结束本线程的消息循环。
        unsafe { PostQuitMessage(0) };
    }
}

/// 按条目树构建弹出菜单。
fn build_menu(items: &[MenuItem]) -> Option<HMENU> {
    // SAFETY: 创建并填充菜单；失败的条目跳过。
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for it in items {
            match it {
                MenuItem::Separator => {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                }
                MenuItem::Command {
                    id, label, enabled, ..
                } => {
                    let flags = if *enabled {
                        MF_STRING
                    } else {
                        MF_STRING | MF_GRAYED
                    };
                    let _ = AppendMenuW(menu, flags, *id as usize, &HSTRING::from(label.as_str()));
                }
                MenuItem::Submenu { label, items } => {
                    if let Some(sub) = build_menu(items) {
                        let _ = AppendMenuW(
                            menu,
                            MF_STRING | MF_POPUP,
                            sub.0 as usize,
                            &HSTRING::from(label.as_str()),
                        );
                    }
                }
            }
        }
        Some(menu)
    }
}

/// 点击托盘图标：以“托盘之前”的前台窗口为目标弹出菜单，选中后发出 `Event::Menu`。
fn show_tray_menu(hwnd: HWND) {
    // SAFETY: 只读查询窗口是否存在。
    let target = HISTORY.with_borrow(|h| {
        h.menu_target(|k| unsafe { IsWindow(Some(HWND(k as usize as *mut _))) }.as_bool())
    });
    let items = CONTROL.with_borrow(|c| c.as_ref().map(|c| c.menu.clone()).unwrap_or_default());
    let Some(menu) = build_menu(&items) else {
        return;
    };
    let mut pt = POINT::default();
    // SAFETY: 弹出菜单的标准步骤：先把本窗口设为前台，菜单返回后投递 WM_NULL。
    let id = unsafe {
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let id = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        )
        .0 as u32;
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        id
    };
    if id != 0 {
        dispatch(Event::Menu {
            id,
            target: target.map(|k| Window(HWND(k as usize as *mut _))),
        });
    }
}

/// 前台窗口变化：更新历史，发出 `FocusChanged`、必要时 `ForegroundApp`，检查键盘布局变化。
fn on_foreground(hwnd: HWND) {
    if hwnd.is_invalid() {
        return;
    }
    let key = hwnd.0 as usize as u64;
    snapshot::on_foreground(hwnd);
    let is_target = layout_target(hwnd);
    HISTORY.with_borrow_mut(|h| h.on_foreground(key, &class_name(hwnd), is_target));
    super::hover::on_focus_changed(hwnd);
    dispatch(Event::FocusChanged(is_target.then_some(key)));
    let app = exe_name(process_id(hwnd));
    if LAST_APP.with_borrow(|last| *last != app) {
        LAST_APP.with_borrow_mut(|last| *last = app.clone());
        dispatch(Event::ForegroundApp(app));
    }
    let mut tid_pid = 0u32;
    // SAFETY: 只读查询前台线程及其键盘布局。
    let hkl = unsafe {
        GetKeyboardLayout(
            windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
                hwnd,
                Some(&mut tid_pid),
            ),
        )
    };
    let changed = CONTROL.with_borrow_mut(|c| {
        let c = c.as_mut()?;
        (c.hkl != hkl).then(|| c.hkl = hkl)
    });
    if changed.is_some() {
        dispatch(Event::KeyboardLayoutChanged);
    }
}

/// 实际前台窗口与上次处理的不同时调用 `on_foreground`。
///
/// 前台以 `GetForegroundWindow()` 为准，不信任钩子事件里的窗口（实测两者会不一致）：
/// 后台程序新开、创建时拿不到前台的窗口，创建时就有它的前台事件但实际前台未变；
/// 用户第一次点击它、它真正成为前台时却没有事件。钩子事件与定时器都只触发这里的检查，
/// 定时器补上缺失的事件。
fn check_foreground() {
    // SAFETY: 只读查询前台窗口。
    let fg = unsafe { GetForegroundWindow() };
    if is_new_foreground(fg) {
        super::hyper::foreground_changed(process_id(fg));
        on_foreground(fg);
    }
}

/// `fg` 是否是要处理的前台变化：句柄有效、不是本程序的窗口（托盘菜单、隐藏主窗口）、与上次处理的不同；
/// 是时记为上次处理的窗口。本程序的窗口不更新记录，菜单关闭、前台回到原窗口时不算变化。
fn is_new_foreground(fg: HWND) -> bool {
    if fg.is_invalid() || fg.0 as usize == LAST_FG.get() || process_id(fg) == std::process::id() {
        return false;
    }
    LAST_FG.set(fg.0 as usize);
    true
}

/// 前台与输入桌面切换两个钩子的回调：只投递消息，由主循环处理，避免在处理事件的过程中重入（见 `busy`）。
unsafe extern "system" fn on_win_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    _hwnd: HWND,
    _obj: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    let msg = if event == EVENT_SYSTEM_DESKTOPSWITCH {
        WM_DESKTOP_SWITCH
    } else {
        WM_FOREGROUND
    };
    // SAFETY: 向本线程的隐藏主窗口投递消息。
    let _ = unsafe { PostMessageW(Some(MAIN.get()), msg, WPARAM(0), LPARAM(0)) };
}

/// 处理隐藏主窗口的消息并返回系统所需的消息结果。重入时延后派发托盘事件。
///
/// # 安全性
/// 仅由系统在窗口所属线程调用，句柄和参数须符合对应消息的约定。
unsafe extern "system" fn main_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_HOTKEY => {
            // 先按实际前台更新：用户可能刚切到忽略名单中的应用而没有前台事件，定时检查尚未执行
            check_foreground();
            dispatch(Event::Hotkey(wparam.0 as u32));
        }
        WM_FOREGROUND => check_foreground(),
        WM_DESKTOP_SWITCH => super::hyper::desktop_switched(),
        WM_TIMER if wparam.0 == FOREGROUND_TIMER => check_foreground(),
        WM_TIMER if (SESSION_TIMER_BASE + 1..=SESSION_TIMER_BASE + 0xFF).contains(&wparam.0) => {
            on_session_timer(hwnd, (wparam.0 - SESSION_TIMER_BASE) as u32)
        }
        WM_SESSION_TIMER if busy() => {
            // SAFETY: 仍在处理事件：继续推迟（见 `busy`）。
            let _ = unsafe { PostMessageW(Some(hwnd), msg, wparam, lparam) };
        }
        WM_SESSION_TIMER => dispatch(Event::Timer(wparam.0 as u32)),
        WM_TIMER if wparam.0 == snapshot::CHANGES_TIMER => snapshot::changes_due(),
        WM_TIMER if wparam.0 == super::drag::DRAG_TIMER => super::drag::on_timer(),
        WM_TIMER if wparam.0 == super::hover::HOVER_TIMER => super::hover::on_timer(),
        WM_DISPLAYCHANGE => snapshot::note_display_change(),
        WM_TIMER if wparam.0 == rawinput::RECHECK_TIMER => rawinput::on_recheck_timer(hwnd),
        WM_TIMER if wparam.0 == rawinput::PROBE_TIMER => rawinput::on_probe_timer(hwnd),
        rawinput::WM_HOOK_SEEN => rawinput::on_hook_seen(wparam.0, lparam.0),
        WM_INPUT => {
            rawinput::on_input(hwnd, lparam);
            // SAFETY: WM_INPUT 处理后须交给默认处理，系统才会释放这条输入。
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        WM_RUN_JOB if busy() => {
            // SAFETY: 处理事件期间收到唤醒：重新投递，回到主循环再执行任务（见 `busy`）。
            let _ = unsafe { PostMessageW(Some(hwnd), WM_RUN_JOB, WPARAM(0), LPARAM(0)) };
        }
        WM_RUN_JOB => run_jobs(),
        WM_WTSSESSION_CHANGE
            if matches!(wparam.0 as u32, WTS_SESSION_LOCK | WTS_SESSION_UNLOCK) =>
        {
            if wparam.0 as u32 == WTS_SESSION_LOCK {
                // 锁屏期间钩子收不到松开：结束进行中的拖动，不让窗口在解锁后继续跟着光标。
                super::drag::abort();
            }
            dispatch(Event::ScreenLocked(wparam.0 as u32 == WTS_SESSION_LOCK));
        }
        WM_TRAY if busy() => {
            // SAFETY: 处理事件期间收到托盘点击：重新投递，回到主循环再弹菜单（见 `busy`）。
            let _ = unsafe { PostMessageW(Some(hwnd), msg, wparam, lparam) };
        }
        WM_TRAY if matches!(lparam.0 as u32, WM_LBUTTONUP | WM_RBUTTONUP) => show_tray_menu(hwnd),
        WM_TRAY if lparam.0 as u32 == NIN_BALLOONUSERCLICK => {
            if let Some(url) = BALLOON_URL.with_borrow_mut(Option::take) {
                dispatch(Event::UpdateNoticeClicked(url));
            }
        }
        m if m != 0 && m == TASKBAR_CREATED.get() => {
            let visible = TRAY_VISIBLE.get();
            if visible {
                add_tray(hwnd);
            }
            log::info!("menu: icon visible={visible}");
        }
        // SAFETY: 其余消息交给默认处理。
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    LRESULT(0)
}

/// 运行事件循环直到处理者调用 `Control::quit`。进入循环前依次发出当前的 `ForegroundApp`、`FocusChanged` 与 `Started`。
pub fn run(handler: Box<dyn Handler>) {
    // SAFETY: 在本线程注册窗口类、创建隐藏主窗口、安装前台钩子并运行消息循环；退出前逐一清理。
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return;
        };
        let class = w!("TabTileMain");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(main_proc),
            hInstance: module.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        TASKBAR_CREATED.set(RegisterWindowMessageW(w!("TaskbarCreated")));
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class,
            w!("TabTile"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(module.into()),
            None,
        ) else {
            return;
        };
        MAIN.set(hwnd);
        MAIN_HWND.store(hwnd.0 as usize, std::sync::atomic::Ordering::SeqCst);
        let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
        add_tray(hwnd);
        let hook = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(on_win_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        let desktop_hook = SetWinEventHook(
            EVENT_SYSTEM_DESKTOPSWITCH,
            EVENT_SYSTEM_DESKTOPSWITCH,
            None,
            Some(on_win_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        let fg = GetForegroundWindow();
        let hkl = GetKeyboardLayout(
            windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(fg, None),
        );
        CONTROL.with_borrow_mut(|c| {
            *c = Some(Control {
                hwnd,
                hotkeys: Vec::new(),
                hkl,
                menu: Vec::new(),
                quit: false,
            })
        });
        HANDLER.with_borrow_mut(|h| *h = Some(handler));
        check_foreground();
        SetTimer(Some(hwnd), FOREGROUND_TIMER, FOREGROUND_POLL_MS, None);
        overlay::prewarm();
        dispatch(Event::Started);
        if !CONTROL.with_borrow(|c| c.as_ref().is_some_and(|c| c.quit)) {
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        updater::cleanup();
        CONTROL.with_borrow_mut(|c| {
            if let Some(c) = c.as_mut() {
                c.unregister_all_hotkeys();
            }
            *c = None;
        });
        HANDLER.with_borrow_mut(|h| *h = None);
        let _ = KillTimer(Some(hwnd), FOREGROUND_TIMER);
        let _ = UnhookWinEvent(hook);
        let _ = UnhookWinEvent(desktop_hook);
        hookrt::stop();
        snapshot::stop_change_tracking();
        // 绘图对象应在 snapshot 解除本线程的 COM 初始化之前释放。
        overlay::shutdown();
        numbers::shutdown();
        snapshot::shutdown();
        let _ = WTSUnRegisterSessionNotification(hwnd);
        MAIN_HWND.store(0, std::sync::atomic::Ordering::SeqCst);
        JOBS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(hwnd));
        let _ = DestroyWindow(hwnd);
    }
}

/// 用系统默认方式打开目录或文件。
pub fn open_path(path: &Path) {
    // SAFETY: 打开路径，不需要窗口句柄。
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(path.as_os_str()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow;

    /// 模拟“正在处理事件”：处理者已被取走、`CONTROL` 被可变借用，期间执行 `f`。
    fn while_dispatching(f: impl FnOnce()) {
        CONTROL.with_borrow_mut(|c| {
            *c = Some(Control {
                hwnd: HWND::default(),
                hotkeys: Vec::new(),
                hkl: HKL::default(),
                menu: Vec::new(),
                quit: false,
            })
        });
        CONTROL.with_borrow_mut(|_| f());
        CONTROL.with_borrow_mut(|c| *c = None);
    }

    #[test]
    fn foreground_hook_during_dispatch_is_deferred() {
        // SAFETY: 测试中直接调用钩子回调；桌面窗口句柄总是有效。
        while_dispatching(|| unsafe {
            on_win_event(
                HWINEVENTHOOK::default(),
                EVENT_SYSTEM_FOREGROUND,
                GetDesktopWindow(),
                0,
                0,
                0,
                0,
            )
        });
    }

    #[test]
    fn own_and_repeated_windows_are_not_foreground_changes() {
        use windows::Win32::UI::WindowsAndMessaging::HWND_MESSAGE;
        // SAFETY: 测试中创建本进程的消息窗口（系统类 STATIC），用完销毁。
        let own = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("创建消息窗口");
        // SAFETY: 桌面窗口句柄总是有效，属于其他进程。
        let other = unsafe { GetDesktopWindow() };
        assert!(!is_new_foreground(own), "本程序的窗口不算前台变化");
        assert!(is_new_foreground(other));
        assert!(!is_new_foreground(other), "同一窗口只处理一次");
        assert!(!is_new_foreground(HWND::default()));
        // SAFETY: 销毁上面创建的窗口。
        let _ = unsafe { DestroyWindow(own) };
    }

    #[test]
    fn hotkey_checks_foreground_first() {
        use std::rc::Rc;
        /// 只记录事件种类的处理者。
        struct Recorder(Rc<RefCell<Vec<String>>>);
        impl Handler for Recorder {
            fn handle(&mut self, event: Event, _ctl: &mut Control) {
                let name = format!("{event:?}");
                let kind = name.split(['(', ' ']).next().unwrap_or_default().to_owned();
                self.0.borrow_mut().push(kind);
            }
        }
        let seen = Rc::new(RefCell::new(Vec::new()));
        CONTROL.with_borrow_mut(|c| {
            *c = Some(Control {
                hwnd: HWND::default(),
                hotkeys: Vec::new(),
                hkl: HKL::default(),
                menu: Vec::new(),
                quit: false,
            })
        });
        HANDLER.with_borrow_mut(|h| *h = Some(Box::new(Recorder(seen.clone()))));
        // SAFETY: 测试中直接调用窗口过程；前台窗口属于其他进程，与“上次处理的前台”(0) 不同。
        unsafe { main_proc(HWND::default(), WM_HOTKEY, WPARAM(1), LPARAM(0)) };
        HANDLER.with_borrow_mut(|h| *h = None);
        CONTROL.with_borrow_mut(|c| *c = None);
        let seen = seen.borrow();
        assert_eq!(seen.last().map(String::as_str), Some("Hotkey"), "{seen:?}");
        assert!(
            seen.iter().any(|e| e == "ForegroundApp"),
            "热键之前应先按实际前台更新：{seen:?}"
        );
    }

    #[test]
    fn tray_click_during_dispatch_is_deferred() {
        // SAFETY: 测试中直接调用窗口过程。
        while_dispatching(|| unsafe {
            main_proc(
                HWND::default(),
                WM_TRAY,
                WPARAM(0),
                LPARAM(WM_LBUTTONUP as isize),
            );
        });
    }
}
