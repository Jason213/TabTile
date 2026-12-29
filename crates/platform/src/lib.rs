//! TabTile 平台层：窗口读写、显示器、事件循环、全局快捷键与窗口切换器。
//!
//! macOS 与 Windows 各有一份实现，对外函数同名；坐标约定见 `tabtile_core::geometry`。

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tabtile_core::i18n::{self, Label, Lang, Localized};

pub use tabtile_core::geometry::{Display, Rect};
pub use tabtile_core::hover_focus::HoverFocusSettings;
pub use tabtile_core::hyper::{HyperKey, HyperRelay, HyperStatus};
pub use tabtile_core::repeat::WindowKey;
pub use tabtile_core::switcher::{
    ActionKey, AppId, AppRecord, Browser, Exception, ItemId, NavKey, NoIntercept, OverlayModel,
    Snapshot, TabClose, TabId, TabInfo, TabRead, TabRef, TabTarget, TriggerSpec, WindowRecord,
};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

/// 一个窗口的当前状态。`frame` 为可见外框（平台原生单位）；`app` 为 macOS bundle id 或 Windows 可执行文件名（小写）。
#[derive(Clone, Debug, PartialEq)]
pub struct WindowInfo {
    pub key: WindowKey,
    pub frame: Rect,
    pub fullscreen: bool,
    pub maximized: bool,
    pub resizable: bool,
    pub app: String,
}

/// 注册全局快捷键失败的原因。
#[derive(Clone, Debug, PartialEq)]
pub enum HotkeyError {
    /// 被系统或其他程序占用（注册失败）。
    Occupied,
    /// Windows 上 Ctrl+Alt+该键会经 AltGr 产生字符或死键；内容为说明。
    AltGr(Localized<String>),
    /// 平台无法映射该按键。
    UnsupportedKey,
    /// 平台机制不可用（例如 Windows 键盘钩子或其健康检查无法启动）；内容为说明。
    Unavailable(Label),
}

/// 菜单栏或托盘菜单的条目。
#[derive(Clone, Debug, PartialEq)]
pub enum MenuItem {
    Command {
        id: u32,
        label: String,
        enabled: bool,
        /// 菜单打开时可直接按的快捷键：macOS 为 ⌘ 加该字符（菜单里显示在右侧）。
        /// Windows 托盘菜单没有这类快捷键，忽略该字段；访问键写在 `label` 的 `&` 后。
        key: Option<char>,
    },
    Submenu {
        label: String,
        items: Vec<MenuItem>,
    },
    Separator,
}

/// 一个应用：显示名与标识（macOS bundle id，Windows 小写 exe 文件名）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppEntry {
    pub name: String,
    pub id: String,
}

/// 开机（登录时）启动的登记状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginItem {
    Off,
    On,
    /// 已登记，但需要用户在系统设置里允许（仅 macOS）。
    NeedsApproval,
}

/// 发新版本通知的即时结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    /// 系统已接受通知（Windows 托盘气泡已发出）。
    Shown,
    /// 没有发出去：托盘图标隐藏、系统调用失败，或不在应用包内运行；之后再试。
    Failed,
    /// 已开始异步提交（macOS 申请授权后提交），结果稍后以 `Event::UpdateNoticeDone` 送回。
    Pending,
}

/// 缩略图样式下一项实际显示的预览：窗口缩略图，或大号应用图标（拿不到画面时）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewKind {
    Thumbnail,
    Icon,
}

/// 一张图标位图：RGBA8，预乘 alpha，按行从上到下。
#[derive(Clone, PartialEq)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl fmt::Debug for Bitmap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Bitmap({}x{})", self.width, self.height)
    }
}

/// 一次取图标请求的结果：`requested` 为本次请求的全部应用，`icons` 只含取到的位图。
#[derive(Clone, Debug, PartialEq)]
pub struct IconBatch {
    pub requested: Vec<AppId>,
    pub icons: Vec<(AppId, Arc<Bitmap>)>,
}

/// 浮层上的鼠标事件；下标为图标格序号。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayMouse {
    Moved,
    Hover(usize),
    Click(usize),
    ClickOutside,
    /// 滚轮：单位为行，正数表示显示更靠后的行（标题列表与缩略图样式）。
    Scroll(i32),
}

/// 切换器的拦截策略：`enabled` 为已授权且未暂停；`exceptions` 为例外应用表。
#[derive(Clone, Debug, PartialEq)]
pub struct SwitcherPolicy {
    pub enabled: bool,
    pub exceptions: Vec<Exception>,
}

/// Hyper Key 的拦截策略（常驻进程在 Hyper Key 已开启、已授权且未暂停时下发，否则下发 `None`）。
/// 例外应用沿用切换器策略下发的例外表。
#[derive(Clone, Debug, PartialEq)]
pub struct HyperPolicy {
    pub key: HyperKey,
    /// 单独点按 Hyper Key 时是否切换一次大写锁定（只在 Hyper Key 为大写锁定时可能为 true）。
    pub tap_caps_lock: bool,
    /// macOS 把选定键映射成的中转键；Windows 不用。
    pub relay: HyperRelay,
    /// TabTile 的 ✦ 快捷键：主键 → 快捷键编号（命中时以 `Event::Hotkey(编号)` 送回）。
    pub hotkeys: Vec<(tabtile_core::shortcut::Key, u32)>,
}

/// 鼠标拖动窗口的策略（常驻进程在配置开启、已授权且未暂停时下发，否则下发 `None`）。
#[derive(Clone, Debug, PartialEq)]
pub struct DragPolicy {
    pub move_mods: tabtile_core::shortcut::Mods,
    pub resize_mods: tabtile_core::shortcut::Mods,
    /// 不触发的应用（布局忽略）：macOS 为 bundle id，Windows 为小写可执行文件名；比较不区分大小写。
    pub ignored_apps: Vec<String>,
}

/// 记一行策略日志：`drag: policy move=… resize=…` 或 `drag: policy off`。
fn log_drag_policy(policy: Option<&DragPolicy>) {
    match policy {
        Some(p) => log::info!(
            "drag: policy move={} resize={}",
            tabtile_core::drag::mods_text(p.move_mods),
            tabtile_core::drag::mods_text(p.resize_mods)
        ),
        None => log::info!("drag: policy off"),
    }
}

/// 记一行悬停聚焦的策略日志：`hover: policy delay=… stop=… …` 或 `hover: policy off`。
fn log_hover_policy(policy: Option<&HoverFocusSettings>) {
    match policy {
        Some(p) => log::info!(
            "hover: policy delay={} stop={} multi={} change={} space={} key={} ignored={}",
            p.delay_ms,
            p.require_stop,
            p.require_multiple_displays,
            p.require_display_change,
            p.ignore_space_change,
            p.pause_key.name(),
            p.ignored_apps.len()
        ),
        None => log::info!("hover: policy off"),
    }
}

/// 平台事件。`Started` 之前平台会先发出当前的 `ForegroundApp` 与 `FocusChanged`。
#[derive(Debug)]
pub enum Event {
    Started,
    Hotkey(u32),
    /// 菜单命令；`target` 为打开菜单前的前台窗口（不是布局目标时为 `None`）。
    Menu {
        id: u32,
        target: Option<Window>,
    },
    /// 前台应用变化：macOS 为 bundle id，Windows 为可执行文件名（小写）。
    ForegroundApp(String),
    /// 焦点窗口变化；新焦点不是可布局窗口时为 `None`。
    FocusChanged(Option<WindowKey>),
    /// 仅 Windows：前台线程的键盘布局变化，需要重新注册快捷键。
    KeyboardLayoutChanged,
    /// 切换快捷键触发：`set` 为套号，`reverse` 为反向组合，`at_ms` 为触发时刻（`now_ms` 时钟）。
    SwitcherOpen {
        set: usize,
        reverse: bool,
        at_ms: u64,
    },
    /// 会话期间的一次按键（已映射）；`at_ms` 为按键实际发生的时刻（`now_ms` 时钟），主线程排队处理时也按它计时。
    SessionKey {
        key: NavKey,
        repeat: bool,
        at_ms: u64,
    },
    /// 会话的按住键中有一个松开。
    HoldReleased,
    /// 会话被平台中断（例如键盘钩子失效后重装），应结束会话、不切换。
    SessionAborted,
    /// 浮层上的鼠标事件。
    Overlay(OverlayMouse),
    /// `Control::after` 设置的定时器到点。
    Timer(u32),
    /// 一次取图标请求完成。
    IconsReady(IconBatch),
    /// 会话期间窗口有变化（已合并）。
    WindowsChanged,
    /// 平台报告过的窗口已不存在。
    WindowGone(WindowKey),
    /// 应用进程退出。
    AppExited(u32),
    /// 屏幕锁定（true）或解锁（false）。
    ScreenLocked(bool),
    /// 仅 macOS：缩略图会话 `session` 的截取许可结果（内容列表成功为 true，得知拒绝为 false），每会话至多各一次。
    CaptureAccess {
        session: u64,
        granted: bool,
    },
    /// 仅 macOS：已运行的应用被再次打开（访达、启动台或 `open`）。
    Reopen,
    /// 由 `wake_ipc()` 在任意线程触发：IPC 入站队列有新消息。
    IpcWake,
    /// `fetch_release` 的结果，每次请求恰好一次：`Ok` 为 HTTP 200 的 UTF-8 响应体，
    /// 其余（状态码不是 200、网络错误、超时、不是 UTF-8）为 `Err(原因)`。
    ReleaseFetched(Result<String, String>),
    /// 仅 macOS：`notify_update` 返回 `Notice::Pending` 后的结果，每次恰好一次。`true` 为系统已接受通知，
    /// 或用户拒绝了通知权限（都不再提醒这一版）；`false` 为出错，之后再试。
    UpdateNoticeDone(bool),
    /// 用户点击新版本通知，携带该通知原先对应的发布页。
    UpdateNoticeClicked(String),
    /// 用户在更新窗口跳过的版本号，不含前导 `v`。
    UpdateSkipped(String),
    /// 仅 Windows：安装程序已启动，常驻程序应正常退出。
    QuitForUpdate,
    /// `Control::begin_recording(token)` 的结果：抓到的组合，`None` 为不带修饰键的 Esc（取消）。每次开始录制至多一次。
    /// `hyper` 为该组合是按住 Hyper Key 得到的（修饰键为四个全按）。
    Recorded {
        token: u32,
        shortcut: Option<tabtile_core::shortcut::Shortcut>,
        hyper: bool,
    },
    /// macOS 应用功能键草稿的扩展输出。只在录入期间返回 F13–F20，不进入全局绑定表。
    #[cfg(target_os = "macos")]
    ExtendedFunctionRecorded {
        token: u32,
        modifiers: tabtile_core::shortcut::Mods,
        number: u8,
    },
    /// `request_tabs` 的结果，每次请求恰好一次。
    TabsRead(TabsReadData),
    /// `close_tab` 的结果，每次请求恰好一次。
    TabClosed(TabClosedData),
    /// `switch_tab` 核实目标标签已成为当前后，请切到它所在的窗口；核实不了时不投递。
    TabSwitched(WindowKey),
}

/// 一次标签读取的结果：`token` 为请求时的会话号，`reads` 为各窗口的读取结果（顺序同请求）。
#[derive(Debug)]
pub struct TabsReadData {
    pub token: u64,
    pub reads: Vec<(WindowKey, TabRead)>,
}

/// 一次关闭标签页的结果：`token` 为请求时的会话号，`target` 为关闭目标。
#[derive(Debug)]
pub struct TabClosedData {
    pub token: u64,
    pub target: TabTarget,
    pub result: TabClose,
}

/// 事件处理者（常驻程序实现）。在主线程上被调用，`ctl` 用于注册快捷键、设置菜单等。
pub trait Handler {
    fn handle(&mut self, event: Event, ctl: &mut Control);
}

/// 平台调用失败的原因。
#[derive(Debug)]
pub enum PlatformError {
    /// 未获得辅助功能授权（macOS）。
    NotTrusted,
    /// 系统拒绝访问，例如目标窗口以管理员身份运行（Windows UIPI）。约定：返回它时没有对窗口做任何写入。
    AccessDenied,
    /// 窗口已不存在或读不到属性。
    Gone,
    /// 有界等待超时。
    Timeout(Label),
    /// 该窗口状态无法由本程序处理，例如无法退出的全屏、窗口无响应。约定：返回它时没有对窗口做任何写入。
    Unsupported(Label),
    /// 其他系统错误。
    Os(String),
    /// 需要随界面语言显示的系统操作失败详情。
    LocalizedOs(Localized<String>),
}

impl PlatformError {
    /// 返回设置或通知中的错误说明。操作系统自身提供的详情保留原文。
    pub fn message(&self, lang: Lang) -> String {
        match self {
            Self::NotTrusted => i18n::AX_DENIED.text(lang).into(),
            Self::AccessDenied => i18n::ACCESS_DENIED.text(lang).into(),
            Self::Gone => i18n::WINDOW_GONE.text(lang).into(),
            Self::Timeout(what) => lang.timeout(what.text(lang)),
            Self::Unsupported(msg) => msg.text(lang).into(),
            Self::Os(msg) => lang.system_error(msg),
            Self::LocalizedOs(msg) => lang.system_error(msg.get(lang)),
        }
    }
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message(Lang::Zh))
    }
}

impl std::error::Error for PlatformError {}

/// 会话定时器 token 的取值范围（`1..=0xFF`，Windows 的原生定时器 id 为 `0x100 + token`，避开平台自用的 id）；超出时 debug 构建断言失败，release 写日志并忽略。
pub(crate) fn timer_token_ok(token: u32) -> bool {
    let ok = (1..=0xFF).contains(&token);
    debug_assert!(ok, "定时器 token {token} 超出 1..=0xFF");
    if !ok {
        log::error!("定时器 token {token} 超出 1..=0xFF，已忽略");
    }
    ok
}

/// 回读稳定：相隔 `poll` 的两次读数相同即视为稳定；最多等 `budget`，超时返回最后一次读数。
pub(crate) fn settle(
    read: impl Fn() -> Option<Rect>,
    poll: Duration,
    budget: Duration,
) -> Option<Rect> {
    let started = Instant::now();
    let mut last = read();
    loop {
        if started.elapsed() >= budget {
            return last;
        }
        std::thread::sleep(poll);
        let now = read();
        if now.is_some() && now == last {
            return now;
        }
        last = now;
    }
}

/// 回读稳定的间隔与上限：相隔 50ms 的两次回读相同即视为稳定，最多等 500ms。
pub(crate) const SETTLE_POLL: Duration = Duration::from_millis(50);
pub(crate) const SETTLE_BUDGET: Duration = Duration::from_millis(500);

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn settle_returns_when_two_reads_match() {
        let seq = [
            Rect {
                x: 0,
                y: 0,
                w: 1,
                h: 1,
            },
            Rect {
                x: 5,
                y: 0,
                w: 1,
                h: 1,
            },
            Rect {
                x: 5,
                y: 0,
                w: 1,
                h: 1,
            },
        ];
        let i = Cell::new(0);
        let read = || {
            let r = seq[i.get().min(seq.len() - 1)];
            i.set(i.get() + 1);
            Some(r)
        };
        assert_eq!(
            settle(read, Duration::from_millis(10), Duration::from_millis(500)),
            Some(seq[2])
        );
        assert_eq!(i.get(), 3);
    }

    #[test]
    fn settle_gives_up_after_budget() {
        let n = Cell::new(0);
        let read = || {
            n.set(n.get() + 1);
            Some(Rect {
                x: n.get(),
                y: 0,
                w: 1,
                h: 1,
            })
        };
        let started = Instant::now();
        let last = settle(read, Duration::from_millis(10), Duration::from_millis(60));
        assert!(started.elapsed() >= Duration::from_millis(60));
        assert!(last.is_some());
    }

    #[test]
    fn settle_none_when_unreadable() {
        assert_eq!(
            settle(|| None, Duration::from_millis(5), Duration::from_millis(20)),
            None
        );
    }
}
