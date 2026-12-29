//! Windows 平台实现：窗口读写用 `SetWindowPos` 与 DWM 可见外框，显示器用 `EnumDisplayMonitors`。
//!
//! 进程须声明 Per-Monitor V2 DPI 感知（`init_process`），所有坐标都是物理像素。

mod activate;
mod altgr;
mod apps;
mod drag;
mod event_loop;
mod foreground;
mod fullscreen;
mod hook;
mod hookrt;
mod hover;
mod hyper;
mod icons;
mod keymap;
mod login;
mod numbers;
mod overlay;
mod rawinput;
mod snapshot;
mod switch;
mod switchable;
mod tabs;
mod thumbs;
mod update;
mod updater;
mod window;

use std::path::PathBuf;

use tabtile_core::geometry::sort_displays;
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, HWND, LPARAM, POINT, RECT};
use windows::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_STYLE, GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindowLongW,
    GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsHungAppWindow, IsIconic, IsWindow,
    IsWindowVisible, IsZoomed, SW_MAXIMIZE, SW_RESTORE, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
    ShowWindow, WS_THICKFRAME,
};
use windows::core::{BOOL, PWSTR};

pub use activate::bring_to_front;
pub use apps::{app_from_path, app_name, running_apps};
pub use event_loop::{Control, open_path, run};
pub use fullscreen::{chrome_restored, is_borderless_fullscreen, wait_released};
#[cfg(debug_assertions)]
pub use hookrt::debug_drop_hook_after;
pub use hookrt::{hook_callback_max_us, hook_reinstall_count, wheel_swallowed_count};
pub use icons::{load_icons, request_icons};
pub use login::{login_item, set_login_item};
pub use numbers::display_number_frames;
pub use overlay::{
    overlay_badge_frames, overlay_frame, overlay_parts, overlay_preview_frame,
    overlay_preview_kind, overlay_tile_frame,
};
pub use rawinput::{HookHealth, hook_health};
pub use snapshot::snapshot;
pub use switch::{activate, perform, raise_behind};
pub use switchable::{DesktopClass, WindowFlags, desktop_class, is_switchable};
pub use tabs::{
    close_tab, close_tab_blocking, request_tabs, switch_tab, switch_tab_blocking, tabs_begin,
    tabs_blocking,
};
pub use update::{fetch_release, open_url};
pub use updater::updater_installed;
pub use window::{compensate, is_layout_target};

use crate::{Display, PlatformError, Rect, SETTLE_BUDGET, SETTLE_POLL, WindowInfo, settle};

/// 一个顶层窗口。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window(HWND);

/// 进程初始化：声明 Per-Monitor V2 DPI 感知，须在创建任何窗口之前调用。
pub fn init_process() {
    // SAFETY: 设置本进程的 DPI 感知模式，无其他副作用。
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// 按系统偏好顺序返回当前用户的界面语言标签；无法读取时返回空列表。
pub fn preferred_languages() -> Vec<String> {
    let mut count = 0;
    let mut len = 0;
    // SAFETY: 空缓冲区和初值 0 用于查询所需的 UTF-16 码元数，包括结束符。
    if unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, None, &mut len) }
        .is_err()
        || len == 0
    {
        return Vec::new();
    }
    let mut buffer = vec![0u16; len as usize];
    // SAFETY: buffer 在调用期间可写，len 是其以 UTF-16 码元计的容量。
    if unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut count,
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut len,
        )
    }
    .is_err()
    {
        return Vec::new();
    }
    buffer[..len as usize]
        .split(|&c| c == 0)
        .take(count as usize)
        .map(String::from_utf16_lossy)
        .collect()
}

/// Windows 没有辅助功能授权的概念，恒为 true。
pub fn accessibility_trusted(_prompt: bool) -> bool {
    true
}

fn from_rect(r: RECT) -> Rect {
    Rect {
        x: r.left,
        y: r.top,
        w: r.right - r.left,
        h: r.bottom - r.top,
    }
}

/// 窗口类名。
fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: 只读查询，缓冲区有效。
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// 窗口所属进程号。
fn process_id(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: pid 为有效的输出指针。
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// 当前前台窗口能否作为布局目标（供本模块与事件循环使用）。
pub(crate) fn layout_target(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    // SAFETY: 只读查询窗口状态。
    let (visible, iconic) = unsafe { (IsWindowVisible(hwnd).as_bool(), IsIconic(hwnd).as_bool()) };
    is_layout_target(
        &class_name(hwnd),
        process_id(hwnd) == std::process::id(),
        visible,
        iconic,
    )
}

/// 当前焦点（前台）窗口；不是布局目标时返回 `None`。
pub fn focused_window() -> Option<Window> {
    // SAFETY: 只读查询前台窗口。
    let hwnd = unsafe { GetForegroundWindow() };
    layout_target(hwnd).then_some(Window(hwnd))
}

/// Windows 不需要屏幕录制权限，恒为 true。
pub fn screen_capture_allowed() -> bool {
    true
}

/// Windows 无需请求屏幕录制权限，什么也不做。
pub fn request_screen_capture() {}

/// Windows 没有屏幕录制设置面板，什么也不做。
pub fn open_screen_capture_settings() {}

/// 开始缩略图会话的预览：记下会话号（Windows 的实时缩略图不需要预取；不需要屏幕录制权限，`allowed` 恒为真）。
pub fn begin_previews(session: u64, _allowed: bool) {
    overlay::begin_previews(session);
}

/// 结束缩略图会话的预览。
pub fn end_previews(session: u64) {
    overlay::end_previews(session);
}

/// Windows 不需要预热截图框架，什么也不做。
pub fn prewarm_thumbnails() {}

/// 诊断：当前已注册的 DWM 缩略图数。
pub fn thumb_capture_count() -> u64 {
    overlay::thumb_count()
}

/// 可见外框（DWM 扩展边框）。
fn frame_bounds(hwnd: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    // SAFETY: 输出缓冲区为 RECT。
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut r).cast(),
            size_of::<RECT>() as u32,
        )
    }
    .ok()?;
    Some(from_rect(r))
}

/// 窗口矩形（含不可见边框）。
fn window_rect(hwnd: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    // SAFETY: 输出缓冲区为 RECT。
    unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
    Some(from_rect(r))
}

/// 进程可执行文件名（小写）；取不到时为空串。
fn exe_name(pid: u32) -> String {
    // SAFETY: 以只读查询权限打开进程，用完关闭句柄。
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok =
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
                .is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().unwrap_or_default().to_lowercase()
    }
}

/// 窗口可见外框所在显示器的整块屏幕范围。
fn monitor_of(frame: &Rect) -> Option<Rect> {
    let ds = displays();
    tabtile_core::geometry::display_for(frame, &ds).map(|i| ds[i].frame)
}

/// 读取窗口状态。`fullscreen` 为无边框全屏的候选判据（`is_borderless_fullscreen`）。
pub fn window_info(w: &Window) -> Result<WindowInfo, PlatformError> {
    let hwnd = w.0;
    // SAFETY: 只读查询窗口状态。
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return Err(PlatformError::Gone);
        }
        let frame = frame_bounds(hwnd).ok_or(PlatformError::Gone)?;
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let zoomed = IsZoomed(hwnd).as_bool();
        Ok(WindowInfo {
            key: hwnd.0 as usize as u64,
            frame,
            fullscreen: monitor_of(&frame)
                .is_some_and(|m| is_borderless_fullscreen(style, frame, m, zoomed)),
            maximized: zoomed,
            resizable: style & WS_THICKFRAME.0 != 0,
            app: exe_name(process_id(hwnd)),
        })
    }
}

/// 单调毫秒时钟（`QueryPerformanceCounter` 换算）。
pub fn now_ms() -> u64 {
    let (mut count, mut freq) = (0i64, 0i64);
    // SAFETY: 输出参数为有效整数；两个函数在 Windows XP 之后总是成功。
    unsafe {
        let _ = QueryPerformanceCounter(&mut count);
        let _ = QueryPerformanceFrequency(&mut freq);
    }
    (i128::from(count) * 1000 / i128::from(freq.max(1))) as u64
}

/// 光标所在显示器在 `displays` 中的下标；不在任何显示器上时为 None。坐标为物理像素，与 `displays()` 一致。
pub fn cursor_display(displays: &[Display]) -> Option<usize> {
    let mut p = POINT::default();
    // SAFETY: 输出参数为有效 POINT。
    unsafe { GetCursorPos(&mut p) }.ok()?;
    displays.iter().position(|d| {
        p.x >= d.frame.x && p.x < d.frame.right() && p.y >= d.frame.y && p.y < d.frame.bottom()
    })
}

/// 全部显示器，已按从左到右、从上到下排序；缩放系数为有效 DPI ÷ 96。
pub fn displays() -> Vec<Display> {
    unsafe extern "system" fn collect(m: HMONITOR, _: HDC, _: *mut RECT, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam 指向 displays() 栈上的 Vec，回调期间有效。
        unsafe { &mut *(lparam.0 as *mut Vec<HMONITOR>) }.push(m);
        BOOL(1)
    }
    let mut monitors: Vec<HMONITOR> = Vec::new();
    // SAFETY: 回调只在 EnumDisplayMonitors 返回前被调用。
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(&raw mut monitors as isize),
        )
    };
    let mut out: Vec<Display> = monitors
        .into_iter()
        .map(|m| {
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let (mut dx, mut dy) = (96u32, 96u32);
            // SAFETY: 输出结构体有效。GetDpiForMonitor 读取显示器本身的有效 DPI；这里要的正是显示器的缩放，没有窗口可用，所以不用 GetDpiForWindow。
            unsafe {
                let _ = GetMonitorInfoW(m, &mut info);
                let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            }
            Display {
                id: m.0 as usize as u64,
                frame: from_rect(info.rcMonitor),
                work: from_rect(info.rcWork),
                scale: f64::from(dx) / 96.0,
            }
        })
        .collect();
    sort_displays(&mut out);
    out
}

/// 系统已判定无响应的窗口不写：跨进程调整窗口要等对方处理消息，无响应时会卡住常驻程序的消息循环
/// （实测：宿主停住 20 秒时 `SetWindowPos` 阻塞 15 秒）。还没被判定无响应的忙碌窗口仍可能短暂阻塞。
fn ensure_responsive(hwnd: HWND) -> Result<(), PlatformError> {
    // SAFETY: 只读查询窗口状态。
    if unsafe { IsHungAppWindow(hwnd) }.as_bool() {
        return Err(PlatformError::Unsupported(tabtile_core::i18n::UNRESPONSIVE));
    }
    Ok(())
}

/// 设置窗口的可见外框，返回回读结果。按当前边框补偿后定位；回读与目标不同时按新位置的边框再补偿一次。
/// 窗口已无响应时返回 `Unsupported`，不写入。
pub fn set_frame(w: &Window, target: Rect) -> Result<Rect, PlatformError> {
    let hwnd = w.0;
    ensure_responsive(hwnd)?;
    let mut got = None;
    for pass in 0..2 {
        let (Some(wr), Some(fb)) = (window_rect(hwnd), frame_bounds(hwnd)) else {
            return Err(PlatformError::Gone);
        };
        let r = compensate(target, wr, fb);
        // SAFETY: 对目标窗口定位，不改变 Z 序与激活状态。
        if let Err(e) = unsafe {
            SetWindowPos(
                hwnd,
                None,
                r.x,
                r.y,
                r.w,
                r.h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        } {
            // 只有第一次定位前被拒才是 AccessDenied（约定：未写入）；第二次时窗口已经移动过
            return Err(
                if pass == 0 && e.code() == ERROR_ACCESS_DENIED.to_hresult() {
                    PlatformError::AccessDenied
                } else {
                    PlatformError::Os(e.to_string())
                },
            );
        }
        got = settle(|| frame_bounds(hwnd), SETTLE_POLL, SETTLE_BUDGET);
        if got == Some(target) {
            break;
        }
    }
    got.ok_or(PlatformError::Gone)
}

/// 退出无边框全屏。只对 `F11_EXIT` 中已验证的（进程名, 窗口类）发 F11，其余返回 `Unsupported`，不动作并提示用户。
///
/// 发送前依次确认：修饰键已松开（最多等 1500ms，经热键触发时用户常常还按着）、目标在前台、F11 两个事件都已注入；
/// 任何一步不满足都不发送或返回错误。成功的证据是窗口边框恢复（1000ms 内）。
pub fn exit_fullscreen(w: &Window) -> Result<(), PlatformError> {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    let hwnd = w.0;
    ensure_responsive(hwnd)?;
    let pair = (exe_name(process_id(hwnd)), class_name(hwnd));
    if !fullscreen::F11_EXIT
        .iter()
        .any(|&(e, c)| pair.0 == e && pair.1 == c)
    {
        return Err(PlatformError::Unsupported(
            tabtile_core::i18n::CANNOT_EXIT_FULLSCREEN,
        ));
    }
    // SAFETY: 只读查询按键状态。
    if !wait_released(
        |vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0,
        1500,
        20,
    ) {
        return Err(PlatformError::Timeout(tabtile_core::i18n::WAIT_MODIFIERS));
    }
    if !activate::is_front(hwnd) && !bring_to_front(hwnd) {
        return Err(PlatformError::Unsupported(
            tabtile_core::i18n::CANNOT_FOREGROUND,
        ));
    }
    if fullscreen::send_f11() != 2 {
        return Err(PlatformError::Os("F11 注入不完整".into()));
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1000);
    while std::time::Instant::now() < deadline {
        // SAFETY: 只读查询窗口样式。
        if chrome_restored(unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32) {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    Err(PlatformError::Timeout(tabtile_core::i18n::EXIT_FULLSCREEN))
}

/// 设为系统最大化（true）或还原（false）。窗口已无响应时返回 `Unsupported`。
pub fn set_maximized(w: &Window, on: bool) -> Result<(), PlatformError> {
    ensure_responsive(w.0)?;
    // SAFETY: 改变窗口显示状态。
    unsafe {
        if !IsWindow(Some(w.0)).as_bool() {
            return Err(PlatformError::Gone);
        }
        let _ = ShowWindow(w.0, if on { SW_MAXIMIZE } else { SW_RESTORE });
    }
    Ok(())
}

/// 配置目录：`%APPDATA%\TabTile`。
pub fn config_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join("TabTile")
}

/// 测试与诊断用：按标题查找可见的顶层窗口。
pub fn find_window(title: &str) -> Option<Window> {
    struct Search<'a> {
        title: &'a str,
        found: Option<HWND>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam 指向 find_window 栈上的 Search，回调期间有效。
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut buf = [0u16; 256];
        // SAFETY: 只读查询窗口标题与可见性。
        let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
        if unsafe { IsWindowVisible(hwnd) }.as_bool()
            && String::from_utf16_lossy(&buf[..len.max(0) as usize]) == search.title
        {
            search.found = Some(hwnd);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut search = Search { title, found: None };
    // SAFETY: 回调只在 EnumWindows 返回前被调用。
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut search as isize)) };
    search.found.map(Window)
}

/// 测试与诊断用：窗口句柄的数值（用于在测试中调用其他 Win32 接口）。
pub fn raw_handle(w: &Window) -> isize {
    w.0.0 as isize
}

/// 测试与诊断用：全部可见顶层窗口的 (窗口, 标题, 窗口类, 可执行文件名)。
pub fn list_top_windows() -> Vec<(Window, String, String, String)> {
    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam 指向 list_top_windows 栈上的 Vec，回调期间有效。
        let out = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
        // SAFETY: 只读查询可见性。
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            out.push(hwnd);
        }
        BOOL(1)
    }
    let mut hwnds: Vec<HWND> = Vec::new();
    // SAFETY: 回调只在 EnumWindows 返回前被调用。
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut hwnds as isize)) };
    hwnds
        .into_iter()
        .map(|h| {
            let mut buf = [0u16; 256];
            // SAFETY: 只读查询窗口标题。
            let n = unsafe { GetWindowTextW(h, &mut buf) };
            (
                Window(h),
                String::from_utf16_lossy(&buf[..n.max(0) as usize]),
                class_name(h),
                exe_name(process_id(h)),
            )
        })
        .collect()
}

/// 测试与诊断用：窗口样式（GWL_STYLE）。
pub fn window_style(w: &Window) -> u32 {
    // SAFETY: 只读查询窗口样式。
    unsafe { GetWindowLongW(w.0, GWL_STYLE) as u32 }
}

/// Hyper Key 拦截层的运行状态：`Off`（未在运行）、`Active` 或 `HookUnavailable`。
pub fn hyper_health() -> crate::HyperStatus {
    hyper::health()
}

/// 让主线程处理一次 `Event::IpcWake`（任意线程可调用）。主窗口建立前调用会丢失，调用方在 `Started` 时补取队列。
pub fn wake_ipc() {
    let _ = event_loop::post_job(|| event_loop::dispatch(crate::Event::IpcWake));
}

#[cfg(test)]
mod tests {
    use super::config_dir;

    /// 配置目录按产品名命名，改名后旧目录不会被继续使用。
    #[test]
    fn config_dir_is_named_after_product() {
        assert_eq!(config_dir().file_name().unwrap(), "TabTile");
    }
}
