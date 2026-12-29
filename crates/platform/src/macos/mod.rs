//! macOS 平台实现：窗口读写用辅助功能（AX）接口，显示器用 NSScreen。

mod apps;
mod ax;
mod cmdtab;
mod drag;
mod event_loop;
mod function_keys;
mod hidmap;
mod hidprop;
mod hotkey;
mod hover;
mod hyper;
mod icons;
mod keymap;
mod login;
mod mainq;
mod numbers;
mod overlay;
mod private;
mod record;
mod session;
mod tabs;
mod thumbs;
mod tracking;
mod update;
mod updater;
mod windows;
mod wininfo;

pub use apps::{app_from_path, app_name, running_apps};
pub use event_loop::{Control, open_path, run};
pub use function_keys::function_key_notice;
pub use icons::{load_icons, parse_icon_stream, request_icons};
pub use login::{login_item, set_login_item};
pub use numbers::display_number_frames;
pub use overlay::{
    overlay_badge_frames, overlay_parts, overlay_preview_frame, overlay_preview_kind,
    overlay_tile_frame,
};
pub use session::{
    cmdtab_record_path, set_cmdtab_record_dir, set_symbolic_hotkey_enabled, symbolic_hotkey_enabled,
};
pub use tabs::{
    close_tab, close_tab_blocking, request_tabs, switch_tab, switch_tab_blocking, tabs_begin,
    tabs_blocking,
};
pub use update::{fetch_release, open_url};
pub use updater::updater_installed;
pub use windows::{
    activate, ax_cache_contains, perform, raise_behind, refresh_window_info,
    refresh_window_info_blocking, remote_token_create_times, snapshot,
};

use std::path::PathBuf;
use std::time::{Duration, Instant};

use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSApplicationActivationPolicy, NSEvent, NSRunningApplication, NSScreen, NSWorkspace,
};
use objc2_application_services::AXUIElement;
use objc2_core_foundation::{CFBoolean, CFDictionary, CFRetained, CGPoint, CGSize};
use objc2_foundation::{NSLocale, NSNumber, NSString, NSURL};
use tabtile_core::geometry::sort_displays;

use crate::{Display, PlatformError, Rect, SETTLE_BUDGET, SETTLE_POLL, WindowInfo, settle};

/// 一个窗口：AX 窗口元素及其所属进程。
#[derive(Clone)]
pub struct Window {
    element: CFRetained<AXUIElement>,
    pid: i32,
}

impl std::fmt::Debug for Window {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Window(pid={}, id={:?})",
            self.pid,
            private::window_id(&self.element)
        )
    }
}

/// 进程初始化；macOS 无需处理。
pub fn init_process() {}

/// Hyper Key 拦截层的运行状态：`Off`（未在运行）、`Active`、`MappingLost` 或 `HookUnavailable`。
pub fn hyper_health() -> crate::HyperStatus {
    hyper::health()
}

/// 按系统偏好顺序返回当前用户的界面语言标签；没有首选语言时返回空列表。
pub fn preferred_languages() -> Vec<String> {
    NSLocale::preferredLanguages()
        .iter()
        .map(|tag| tag.to_string())
        .collect()
}

/// 是否已获得辅助功能授权；`prompt` 为 true 且未授权时弹出系统授权提示（不等待用户操作）。
pub fn accessibility_trusted(prompt: bool) -> bool {
    if !prompt {
        // SAFETY: 无参数的只读查询。
        return unsafe { objc2_application_services::AXIsProcessTrusted() };
    }
    // SAFETY: kAXTrustedCheckOptionPrompt 是系统提供的常量 CFString。
    let key = unsafe { objc2_application_services::kAXTrustedCheckOptionPrompt };
    let options = CFDictionary::from_slices(&[key], &[CFBoolean::new(true)]);
    // SAFETY: 选项字典的键为 CFString、值为 CFBoolean，符合该函数的约定。
    unsafe { objc2_application_services::AXIsProcessTrustedWithOptions(Some(options.as_opaque())) }
}

/// 当前焦点窗口；焦点应用没有窗口、焦点元素不是窗口，或焦点在本进程时返回 `None`。
///
/// 焦点应用先取系统级的 `AXFocusedApplication`；部分应用在前台时这一查询稳定返回 `kAXErrorCannotComplete`
/// （实测微信，按其进程号直接查询焦点窗口则正常），此时改用前台应用（`NSWorkspace`）的进程号。
pub fn focused_window() -> Option<Window> {
    // SAFETY: 系统级 AX 元素总是可以创建。
    let system = unsafe { AXUIElement::new_system_wide() };
    let pid = ax::element_attr(&system, "AXFocusedApplication")
        .and_then(|app| ax::pid(&app))
        .or_else(|| {
            NSWorkspace::sharedWorkspace()
                .frontmostApplication()
                .map(|a| a.processIdentifier())
        })?;
    if pid == std::process::id() as i32 {
        return None;
    }
    // SAFETY: 为任意 pid 创建应用元素是安全的；进程不存在时后续读取失败。
    let app = unsafe { AXUIElement::new_application(pid) };
    let element = ax::element_attr(&app, "AXFocusedWindow")?;
    (ax::string_attr(&element, "AXRole").as_deref() == Some("AXWindow"))
        .then_some(Window { element, pid })
}

/// 读取窗口状态。
pub fn window_info(w: &Window) -> Result<WindowInfo, PlatformError> {
    let Some((origin, size)) = ax::frame(&w.element) else {
        return Err(if accessibility_trusted(false) {
            PlatformError::Gone
        } else {
            PlatformError::NotTrusted
        });
    };
    let key = private::window_id(&w.element).ok_or(PlatformError::Gone)?;
    Ok(WindowInfo {
        key: u64::from(key),
        frame: to_rect(origin, size),
        fullscreen: ax::bool_attr(&w.element, "AXFullScreen"),
        maximized: false,
        resizable: ax::is_settable(&w.element, "AXSize"),
        app: bundle_id(w.pid),
    })
}

/// 进程的 bundle id；取不到时为空串。
pub(crate) fn bundle_id(pid: i32) -> String {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|app| app.bundleIdentifier())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// AX 的 pt 坐标四舍五入为整数矩形。
pub(crate) fn to_rect(origin: CGPoint, size: CGSize) -> Rect {
    Rect {
        x: origin.x.round() as i32,
        y: origin.y.round() as i32,
        w: size.width.round() as i32,
        h: size.height.round() as i32,
    }
}

/// 单调毫秒时钟：`CLOCK_UPTIME_RAW`（即 `mach_absolute_time` 的基准，睡眠期间不走），与 Carbon 事件时间同一基准。
pub fn now_ms() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: 输出参数为有效结构；CLOCK_UPTIME_RAW 在 macOS 上总是可用。
    unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut ts) };
    ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000
}

/// 光标位置（左上角为原点的全局坐标，同 `displays()`）；不在主线程时为 None。
pub(crate) fn cursor_point() -> Option<(i32, i32)> {
    let mtm = MainThreadMarker::new()?;
    let primary_h = NSScreen::screens(mtm).iter().next()?.frame().size.height;
    let p = NSEvent::mouseLocation();
    Some((p.x.floor() as i32, (primary_h - p.y).floor() as i32))
}

/// 光标所在显示器在 `displays` 中的下标；不在任何显示器上时为 None。坐标约定同 `displays()`。
pub fn cursor_display(displays: &[Display]) -> Option<usize> {
    let (x, y) = cursor_point()?;
    displays.iter().position(|d| {
        x >= d.frame.x && x < d.frame.right() && y >= d.frame.y && y < d.frame.bottom()
    })
}

/// 全部显示器，已按从左到右、从上到下排序。只能在主线程调用，否则返回空列表。
pub fn displays() -> Vec<Display> {
    let Some(mtm) = MainThreadMarker::new() else {
        log::error!("displays() 必须在主线程调用");
        return Vec::new();
    };
    let screens = NSScreen::screens(mtm);
    let Some(primary_h) = screens.iter().next().map(|s| s.frame().size.height) else {
        return Vec::new();
    };
    // Cocoa 坐标原点在主屏左下角、Y 向上；换算为左上原点、Y 向下。
    let flip = |r: objc2_foundation::NSRect| Rect {
        x: r.origin.x.round() as i32,
        y: (primary_h - (r.origin.y + r.size.height)).round() as i32,
        w: r.size.width.round() as i32,
        h: r.size.height.round() as i32,
    };
    let mut out: Vec<Display> = screens
        .iter()
        .map(|s| {
            let id = s
                .deviceDescription()
                .objectForKey(&NSString::from_str("NSScreenNumber"))
                .and_then(|v| v.downcast::<NSNumber>().ok())
                .map_or(0, |n| u64::from(n.unsignedIntValue()));
            Display {
                id,
                frame: flip(s.frame()),
                work: flip(s.visibleFrame()),
                scale: 1.0,
            }
        })
        .collect();
    sort_displays(&mut out);
    out
}

/// 设置窗口的可见外框，返回回读结果。依次设置尺寸、位置、尺寸：跨屏时有些应用会按旧屏约束尺寸。
///
/// 应用开启了 `AXEnhancedUserInterface`（辅助功能类软件常会打开，实测多数应用为开启）时，系统把每次写入做成动画，
/// 动画期间的后续写入被丢弃，要按几次才到位；所以写入前临时关闭、写完恢复。
pub fn set_frame(w: &Window, target: Rect) -> Result<Rect, PlatformError> {
    let size = CGSize {
        width: f64::from(target.w),
        height: f64::from(target.h),
    };
    let origin = CGPoint {
        x: f64::from(target.x),
        y: f64::from(target.y),
    };
    // SAFETY: 为窗口所属进程创建应用 AX 元素；进程已退出时读写失败，不影响后续流程。
    let app = unsafe { AXUIElement::new_application(w.pid) };
    let enhanced = ax::bool_attr(&app, "AXEnhancedUserInterface");
    if enhanced {
        ax::set_bool(&app, "AXEnhancedUserInterface", false);
    }
    let ok = ax::set_size(&w.element, size)
        & ax::set_position(&w.element, origin)
        & ax::set_size(&w.element, size);
    if enhanced {
        ax::set_bool(&app, "AXEnhancedUserInterface", true);
    }
    if !ok && ax::frame(&w.element).is_none() {
        return Err(PlatformError::Gone);
    }
    settle(
        || ax::frame(&w.element).map(|(o, s)| to_rect(o, s)),
        SETTLE_POLL,
        SETTLE_BUDGET,
    )
    .ok_or(PlatformError::Gone)
}

/// 退出原生全屏：把 `AXFullScreen` 设为 false，等到它读为 false 且相隔 100ms 的两次 frame 相同；最多 3 秒。
///
/// 窗口还在进入全屏的动画中时，系统会忽略这次请求，所以仍是全屏时每 500ms 重新请求一次。
pub fn exit_fullscreen(w: &Window) -> Result<(), PlatformError> {
    if !ax::set_bool(&w.element, "AXFullScreen", false) && ax::frame(&w.element).is_none() {
        return Err(PlatformError::Gone);
    }
    let deadline = Instant::now() + Duration::from_millis(3000);
    let mut last_request = Instant::now();
    let mut last = None;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
        if ax::bool_attr(&w.element, "AXFullScreen") {
            if last_request.elapsed() >= Duration::from_millis(500) {
                ax::set_bool(&w.element, "AXFullScreen", false);
                last_request = Instant::now();
            }
            continue;
        }
        let now = ax::frame(&w.element).map(|(o, s)| to_rect(o, s));
        if now.is_some() && now == last {
            return Ok(());
        }
        last = now;
    }
    Err(PlatformError::Timeout(tabtile_core::i18n::EXIT_FULLSCREEN))
}

/// 是否已授予屏幕录制权限（缩略图样式截图需要）。
pub fn screen_capture_allowed() -> bool {
    objc2_core_graphics::CGPreflightScreenCaptureAccess()
}

/// 请求屏幕录制权限：系统只在第一次弹窗，之后由用户在系统设置里授权。
pub fn request_screen_capture() {
    let _ = objc2_core_graphics::CGRequestScreenCaptureAccess();
}

/// 让主线程处理一次 `Event::IpcWake`（任意线程可调用）。
pub fn wake_ipc() {
    mainq::run(|| event_loop::dispatch(crate::Event::IpcWake));
}

/// 打开系统设置的辅助功能面板。
pub fn open_accessibility_settings() {
    let url = NSURL::URLWithString(&NSString::from_str(
        "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
    ));
    if let Some(url) = url {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// 打开系统设置的屏幕录制面板。
pub fn open_screen_capture_settings() {
    let url = NSURL::URLWithString(&NSString::from_str(
        "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
    ));
    if let Some(url) = url {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// 开始缩略图会话的预览：允许时异步请求可截取内容列表，首帧不等待它；不允许时本会话全部画图标、零次截图。
pub fn begin_previews(session: u64, allowed: bool) {
    thumbs::begin(session, allowed);
}

/// 结束缩略图会话的预览（含首帧前取消）：此后该会话的内容列表与截图结果一律丢弃。
pub fn end_previews(session: u64) {
    thumbs::end(session);
}

/// 后台取一次可截取内容列表，预热 ScreenCaptureKit。
pub fn prewarm_thumbnails() {
    thumbs::prewarm();
}

/// 诊断：累计发起的截图数。
pub fn thumb_capture_count() -> u64 {
    thumbs::capture_count()
}

/// macOS 没有独立的系统最大化状态，什么也不做。
pub fn set_maximized(_w: &Window, _on: bool) -> Result<(), PlatformError> {
    Ok(())
}

/// 配置目录：`~/Library/Application Support/TabTile`。
pub fn config_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join("Library/Application Support/TabTile")
}

/// 测试与诊断用：在普通应用（激活策略为 Regular）的 AX 窗口中按标题查找。
pub fn find_window(title: &str) -> Option<Window> {
    let apps = NSWorkspace::sharedWorkspace().runningApplications();
    apps.iter()
        .filter(|a| a.activationPolicy() == NSApplicationActivationPolicy::Regular)
        .find_map(|a| {
            let pid = a.processIdentifier();
            // SAFETY: 为任意 pid 创建应用元素是安全的；进程不存在时后续读取失败。
            let app = unsafe { AXUIElement::new_application(pid) };
            let windows = ax::attr(&app, "AXWindows")?
                .downcast::<objc2_core_foundation::CFArray>()
                .ok()?;
            // SAFETY: AXWindows 的元素都是 AXUIElement。
            let windows: &objc2_core_foundation::CFArray<AXUIElement> =
                unsafe { windows.cast_unchecked() };
            windows
                .iter()
                .find(|w| ax::string_attr(w, "AXTitle").as_deref() == Some(title))
                .map(|element| Window { element, pid })
        })
}

/// 测试与诊断用：普通应用的 (进程号, bundle id, 窗口标题) 列表。
pub fn list_windows() -> Vec<(i32, String, String)> {
    let mut out = Vec::new();
    for a in NSWorkspace::sharedWorkspace().runningApplications().iter() {
        if a.activationPolicy() != NSApplicationActivationPolicy::Regular {
            continue;
        }
        let pid = a.processIdentifier();
        // SAFETY: 同 find_window。
        let app = unsafe { AXUIElement::new_application(pid) };
        let Some(windows) = ax::attr(&app, "AXWindows")
            .and_then(|v| v.downcast::<objc2_core_foundation::CFArray>().ok())
        else {
            out.push((pid, bundle_id(pid), "<读不到 AXWindows>".into()));
            continue;
        };
        // SAFETY: AXWindows 的元素都是 AXUIElement。
        let windows: &objc2_core_foundation::CFArray<AXUIElement> =
            unsafe { windows.cast_unchecked() };
        for w in windows.iter() {
            out.push((
                pid,
                bundle_id(pid),
                ax::string_attr(&w, "AXTitle").unwrap_or_default(),
            ));
        }
    }
    out
}

/// 测试与诊断用：各屏幕 frame 与 visibleFrame 的原始 Cocoa 坐标。
pub fn describe_screens() -> Vec<String> {
    let Some(mtm) = MainThreadMarker::new() else {
        return Vec::new();
    };
    NSScreen::screens(mtm)
        .iter()
        .map(|s| format!("frame={:?} visible={:?}", s.frame(), s.visibleFrame()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::config_dir;

    /// 配置目录按产品名命名，改名后旧目录不会被继续使用。
    #[test]
    fn config_dir_is_named_after_product() {
        assert!(config_dir().ends_with("Library/Application Support/TabTile"));
    }
}
