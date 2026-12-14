//! macOS 切换器的窗口快照：一次 CGWindowList 加主线程的窗口信息缓存，打开切换器时不做逐应用的 AX 读取。

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration,
};
use objc2_application_services::AXUIElement;
use objc2_core_foundation::{
    CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGRect,
};
use objc2_core_graphics::{
    CGRectMakeWithDictionaryRepresentation, CGWindowListCopyWindowInfo, CGWindowListCreate,
    CGWindowListOption, kCGWindowBounds, kCGWindowLayer, kCGWindowNumber, kCGWindowOwnerPID,
};
use objc2_foundation::NSError;
use tabtile_core::geometry::display_for;

use super::wininfo::{
    AxError, AxSource, ELEMENT_TIMEOUT, PidScan, WinAttrs, WinInfoCache, scan_pid,
};
use super::{ax, mainq, private, tracking};
use crate::{ActionKey, AppRecord, ItemId, PlatformError, Rect, Snapshot, WindowRecord};

/// 一轮后台刷新的总预算。
const ROUND_BUDGET: Duration = Duration::from_millis(300);
/// 列为可切换窗口的最小边长（pt）。
const MIN_SIDE: i32 = 50;

/// 窗口与桌面（Space）的关系。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// 不在任何桌面：未激活的标签页等，不是可切换的窗口。
    Nowhere,
    /// 在某块屏幕正显示的桌面上：是否可切换以公开 AXWindows 为准。
    Current,
    /// 在其他桌面上（或接口取不到）：按原规则查找。
    Other,
}

/// 窗口所在的桌面；`current` 为各屏幕正显示的桌面，取不到时（接口不可用）一律按 `Other` 处理。
///
/// 不在正显示的桌面上、在所属桌面也没有显示且没有最小化的窗口，记为 `Nowhere`：应用关闭后仍保留的窗口对象，
/// 当前桌面上靠公开 AXWindows 排除，其他桌面上没有 AXWindows 可查，会被远程令牌找回而重复列出
/// （例如在全屏应用里打开切换器时）。所属应用隐藏时（`app_hidden`）窗口同样不显示，照常列出。
fn place(wid: u32, current: Option<&HashSet<u64>>, app_hidden: bool) -> Place {
    let Some(current) = current else {
        return Place::Other;
    };
    match private::window_spaces(wid) {
        Some(s) if s.is_empty() => Place::Nowhere,
        Some(s) if s.iter().any(|x| current.contains(x)) => Place::Current,
        Some(_)
            if !app_hidden
                && private::window_state(wid)
                    .is_some_and(|(tags, attrs)| !private::shown_or_minimized(tags, attrs)) =>
        {
            Place::Nowhere
        }
        _ => Place::Other,
    }
}

/// 进程 `pid` 中可能是可切换窗口的 CGWindowList 窗口号（尺寸达标、在某个桌面上），以及其中在当前桌面上的；
/// 只为不在当前桌面的窗口做远程令牌扫描。
fn candidate_ids(
    cg: &[CgWindow],
    pid: i32,
    current: Option<&HashSet<u64>>,
) -> (Vec<u32>, HashSet<u32>) {
    let mut local = HashSet::new();
    let hidden = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .is_some_and(|a| a.isHidden());
    let ids = cg
        .iter()
        .filter(|w| w.pid == pid && w.bounds.w >= MIN_SIDE && w.bounds.h >= MIN_SIDE)
        .filter(|w| match place(w.id, current, hidden) {
            Place::Nowhere => false,
            Place::Current => local.insert(w.id),
            Place::Other => true,
        })
        .map(|w| w.id)
        .collect();
    (ids, local)
}

/// 可在线程间传递的 AX 元素。
#[derive(Clone)]
pub(crate) struct SendElem(pub CFRetained<AXUIElement>);

impl std::fmt::Debug for SendElem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AXUIElement")
    }
}

// SAFETY: CF 对象的引用计数是线程安全的；AX 的每次读取都是独立的跨进程请求。
// 后台线程只在扫描期间使用元素，结果交回主线程后不再在后台使用。
unsafe impl Send for SendElem {}

thread_local! {
    static CACHE: RefCell<WinInfoCache<SendElem>> = RefCell::new(WinInfoCache::default());
    static LAST_FOCUS: Cell<Option<u32>> = const { Cell::new(None) };
}

/// 记录最近一次焦点窗口（在主线程读取并发出 `FocusChanged` 时调用）。
pub(crate) fn set_last_focus(wid: Option<u32>) {
    LAST_FOCUS.set(wid);
}

/// 最近一次记录的焦点窗口号（主线程）。
pub(crate) fn last_focus() -> Option<u32> {
    LAST_FOCUS.get()
}

/// 真实的 AX 读取。
struct RealAx;

impl AxSource for RealAx {
    type Elem = SendElem;

    fn app(&self, pid: i32) -> SendElem {
        // SAFETY: 为任意 pid 创建应用元素是安全的；进程不存在时后续读取失败。
        SendElem(unsafe { AXUIElement::new_application(pid) })
    }

    fn remote_element(&self, pid: i32, token: u32) -> Option<SendElem> {
        private::remote_element(pid, token).map(SendElem)
    }

    fn set_timeout(&self, e: &SendElem, secs: f32) {
        // SAFETY: 只设置该元素的消息超时。
        let _ = unsafe { e.0.set_messaging_timeout(secs) };
    }

    fn windows(&self, app: &SendElem) -> Result<Vec<SendElem>, AxError> {
        let list = ax::attr(&app.0, "AXWindows")
            .and_then(|v| v.downcast::<CFArray>().ok())
            .ok_or(AxError)?;
        // SAFETY: AXWindows 的元素都是 AXUIElement。
        let list: &CFArray<AXUIElement> = unsafe { list.cast_unchecked() };
        Ok(list.iter().map(SendElem).collect())
    }

    fn read(&self, e: &SendElem, deadline: Instant) -> Result<WinAttrs, AxError> {
        // 每个属性都是一次跨进程请求：读取前按剩余预算重设超时，应用在中途停住时整轮不超出预算。
        let step = || {
            let left = deadline.saturating_duration_since(Instant::now());
            if left < Duration::from_millis(1) {
                return Err(AxError);
            }
            self.set_timeout(e, left.min(ELEMENT_TIMEOUT).as_secs_f32());
            Ok(())
        };
        step()?;
        let role = ax::string_attr(&e.0, "AXRole").ok_or(AxError)?;
        if role != "AXWindow" {
            return Ok(WinAttrs::default());
        }
        step()?;
        let wid = private::window_id(&e.0);
        step()?;
        let subrole = ax::string_attr(&e.0, "AXSubrole");
        step()?;
        let title = ax::string_attr(&e.0, "AXTitle").unwrap_or_default();
        step()?;
        let minimized = ax::bool_attr(&e.0, "AXMinimized");
        step()?;
        let fullscreen = ax::bool_attr(&e.0, "AXFullScreen");
        Ok(WinAttrs {
            is_window: true,
            wid,
            subrole,
            title,
            minimized,
            fullscreen,
        })
    }
}

/// CGWindowList 中 layer 为 0 的一个窗口。
struct CgWindow {
    id: u32,
    pid: i32,
    bounds: Rect,
}

/// 屏上窗口号，从前到后；取不到时为 None。`OptionAll` 返回的顺序不随窗口前后变化（实测），
/// 前后顺序只能从屏上列表取；只取窗口号，不复制窗口信息。
fn onscreen_order() -> Option<Vec<u32>> {
    let option =
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let list = CGWindowListCreate(option, 0)?;
    // SAFETY: CGWindowListCreate 返回的数组元素就是 CGWindowID 数值本身（不是 CF 对象），下标在 count 范围内。
    Some(
        (0..list.count())
            .map(|i| unsafe { list.value_at_index(i) } as usize as u32)
            .collect(),
    )
}

/// 按屏上顺序（从前到后）排列：在屏上的在前，按 `on_screen` 的先后；不在屏上的（其他桌面、最小化）在后，保持原顺序。
fn sort_by_screen<T>(items: &mut [T], key: impl Fn(&T) -> u64, on_screen: &[u32]) {
    items.sort_by_key(|t| {
        on_screen
            .iter()
            .position(|w| u64::from(*w) == key(t))
            .unwrap_or(usize::MAX)
    });
}

/// 列出所有桌面上 layer 为 0 的窗口（含最小化、其他桌面、全屏）。
fn cg_windows() -> Vec<CgWindow> {
    list_windows(CGWindowListOption::OptionAll, 0)
}

fn list_windows(option: CGWindowListOption, relative_to: u32) -> Vec<CgWindow> {
    let option = option | CGWindowListOption::ExcludeDesktopElements;
    let Some(list) = CGWindowListCopyWindowInfo(option, relative_to) else {
        return Vec::new();
    };
    // SAFETY: 该函数返回的数组元素都是 CFDictionary<CFString, CFType>；以下键均为 CoreGraphics 导出的常量。
    let (list, k_id, k_pid, k_layer, k_bounds) = unsafe {
        let list: &CFArray<CFDictionary<CFString, CFType>> = list.cast_unchecked();
        (
            list,
            kCGWindowNumber,
            kCGWindowOwnerPID,
            kCGWindowLayer,
            kCGWindowBounds,
        )
    };
    let mut out = Vec::new();
    for info in list.iter() {
        let number = |k: &CFString| {
            info.get(k)
                .and_then(|v| v.downcast::<CFNumber>().ok())
                .and_then(|n| n.as_i64())
        };
        if number(k_layer) != Some(0) {
            continue;
        }
        let (Some(id), Some(pid)) = (number(k_id), number(k_pid)) else {
            continue;
        };
        let Some(dict) = info
            .get(k_bounds)
            .and_then(|v| v.downcast::<CFDictionary>().ok())
        else {
            continue;
        };
        let mut r = CGRect::default();
        // SAFETY: bounds 字典由系统生成，r 为有效的输出结构。
        if !unsafe { CGRectMakeWithDictionaryRepresentation(Some(&dict), &mut r) } {
            continue;
        }
        out.push(CgWindow {
            id: id as u32,
            pid: pid as i32,
            bounds: Rect {
                x: r.origin.x.round() as i32,
                y: r.origin.y.round() as i32,
                w: r.size.width.round() as i32,
                h: r.size.height.round() as i32,
            },
        });
    }
    out
}

/// 拖动查询运行在临时线程，不依赖主线程的切换器缓存，也不扫描其他桌面。
pub(super) fn drag_window(wid: u32, deadline: Instant) -> Option<CFRetained<AXUIElement>> {
    let pid = list_windows(CGWindowListOption::OptionIncludingWindow, wid)
        .into_iter()
        .find(|w| w.id == wid)?
        .pid;
    if pid == std::process::id() as i32 {
        return None;
    }
    let app = RealAx.app(pid);
    let prepare = |e: &SendElem| {
        let left = deadline.saturating_duration_since(Instant::now());
        if left < Duration::from_millis(1) {
            return None;
        }
        RealAx.set_timeout(e, left.min(ELEMENT_TIMEOUT).as_secs_f32());
        Some(())
    };
    prepare(&app)?;
    let focused = ax::element_attr(&app.0, "AXFocusedWindow").map(SendElem);
    let others = || {
        prepare(&app)?;
        RealAx.windows(&app).ok()
    };
    let found = matching_window(wid, focused, others, |w| {
        prepare(w)?;
        private::window_id(&w.0)
    })?;
    Some(found.0)
}

/// 即使是同一进程的焦点窗口，也只有窗口号一致才可以拖动。
fn matching_window<T>(
    wid: u32,
    focused: Option<T>,
    others: impl FnOnce() -> Option<Vec<T>>,
    mut window_id: impl FnMut(&T) -> Option<u32>,
) -> Option<T> {
    let mut matches = |w: &T| window_id(w) == Some(wid);
    focused
        .filter(&mut matches)
        .or_else(|| others()?.into_iter().find(matches))
}

/// 普通应用（激活策略为 Regular，不含本进程）的信息。
struct AppMeta {
    app: String,
    name: String,
    hidden: bool,
    icon_path: String,
}

/// 运行中的普通应用，按进程号。
fn regular_apps() -> HashMap<i32, AppMeta> {
    let own = std::process::id() as i32;
    NSWorkspace::sharedWorkspace()
        .runningApplications()
        .iter()
        .filter(|a| a.activationPolicy() == NSApplicationActivationPolicy::Regular)
        .filter(|a| a.processIdentifier() != own)
        .map(|a| {
            let pid = a.processIdentifier();
            let app = a
                .bundleIdentifier()
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("pid:{pid}"));
            let meta = AppMeta {
                name: a
                    .localizedName()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| app.clone()),
                hidden: a.isHidden(),
                icon_path: a
                    .bundleURL()
                    .and_then(|u| u.path())
                    .map(|p| p.to_string())
                    .unwrap_or_default(),
                app,
            };
            (pid, meta)
        })
        .collect()
}

/// 前台窗口。`windows` 为快照中的 (窗口号, 进程号)，`on_screen` 为屏上窗口号（从前到后，取不到时为 None）。
/// 取前台进程在屏上最靠前、且在快照里的窗口：同一应用内刚点了另一个窗口、焦点通知还没处理时，最近焦点已过期。
/// 屏上列表取到了而前台进程在当前桌面没有可见窗口时为 None，不拿其他桌面的窗口代替；
/// 屏上列表取不到时，取属于前台进程且在快照里的最近焦点。
pub(crate) fn pick_focused(
    last_focus: Option<u32>,
    frontmost_pid: Option<i32>,
    windows: &[(u32, i32)],
    on_screen: Option<&[u32]>,
) -> Option<u32> {
    let front = frontmost_pid?;
    let of_front = |k: &u32| windows.iter().any(|(w, p)| w == k && *p == front);
    match on_screen {
        Some(list) => list.iter().copied().find(of_front),
        None => last_focus.filter(of_front),
    }
}

/// 取一次快照：一次 CGWindowList 加窗口信息缓存，不做逐应用 AX 读取；随后在后台刷新快照涉及的进程。必须在主线程调用。
pub fn snapshot() -> Snapshot {
    if MainThreadMarker::new().is_none() {
        log::error!("snapshot() 必须在主线程调用");
        return Snapshot::default();
    }
    let apps = regular_apps();
    let cg = cg_windows();
    let displays = super::displays();
    let alive: HashSet<u32> = cg.iter().map(|w| w.id).collect();
    super::thumbs::retain(|w| alive.contains(&w));
    let current = private::current_spaces();
    let mut windows: Vec<WindowRecord> = CACHE.with_borrow_mut(|cache| {
        cache.prune(&alive);
        cg.iter()
            .filter(|w| w.bounds.w >= MIN_SIDE && w.bounds.h >= MIN_SIDE)
            .filter_map(|w| {
                let meta = apps.get(&w.pid)?;
                // 不在任何桌面的（未激活的标签页等）不列出。
                if place(w.id, current.as_ref(), meta.hidden) == Place::Nowhere {
                    return None;
                }
                let info = cache.get(w.id);
                match info {
                    Some(i)
                        if i.attrs
                            .subrole
                            .as_deref()
                            .is_some_and(|s| s != "AXStandardWindow" && s != "AXDialog") =>
                    {
                        return None;
                    }
                    None if cache.excluded(w.id, w.pid) => return None,
                    _ => {}
                }
                Some(WindowRecord {
                    key: u64::from(w.id),
                    pid: w.pid as u32,
                    app: meta.app.clone(),
                    app_name: meta.name.clone(),
                    icon_path: meta.icon_path.clone(),
                    title: info.map(|i| i.attrs.title.clone()).unwrap_or_default(),
                    minimized: info.is_some_and(|i| i.attrs.minimized),
                    fullscreen: info.is_some_and(|i| i.attrs.fullscreen),
                    app_hidden: meta.hidden,
                    on_current_desktop: info.and_then(|i| i.on_current_desktop),
                    display: display_for(&w.bounds, &displays),
                    // CGWindowList 的外框（点，含标题栏）；最小化后仍为原外框（实测）。
                    size: (w.bounds.w, w.bounds.h),
                })
            })
            .collect()
    });
    let with_windows: HashSet<u32> = windows.iter().map(|w| w.pid).collect();
    let mut windowless_apps: Vec<AppRecord> = apps
        .iter()
        .filter(|(pid, _)| !with_windows.contains(&(**pid as u32)))
        .map(|(pid, m)| AppRecord {
            pid: *pid as u32,
            app: m.app.clone(),
            app_name: m.name.clone(),
            icon_path: m.icon_path.clone(),
        })
        .collect();
    windowless_apps.sort_by_key(|a| a.pid);
    let front = NSWorkspace::sharedWorkspace().frontmostApplication();
    let front_pid = front.as_ref().map(|a| a.processIdentifier());
    // 快照约定最前的窗口在前：按屏上顺序排列（全量枚举的顺序不反映前后），冷启动没有使用记录时“上一个窗口”才对。
    let on_screen = onscreen_order();
    if let Some(order) = &on_screen {
        sort_by_screen(&mut windows, |w| w.key, order);
    }
    let pairs: Vec<(u32, i32)> = windows
        .iter()
        .map(|w| (w.key as u32, w.pid as i32))
        .collect();
    let snap = Snapshot {
        frontmost_app: front_pid.and_then(|p| apps.get(&p)).map(|m| m.app.clone()),
        focused_window: pick_focused(LAST_FOCUS.get(), front_pid, &pairs, on_screen.as_deref())
            .map(u64::from),
        windows,
        windowless_apps,
    };
    let mut pids: Vec<i32> = Vec::new();
    for p in snap
        .windows
        .iter()
        .map(|w| w.pid)
        .chain(snap.windowless_apps.iter().map(|a| a.pid))
    {
        if !pids.contains(&(p as i32)) {
            pids.push(p as i32);
        }
    }
    refresh_window_info(pids);
    snap
}

/// 在后台刷新这些进程的窗口信息；完成后在主线程合并，会话中缓存有变化时发出 `WindowsChanged`。必须在主线程调用。
pub fn refresh_window_info(pids: Vec<i32>) {
    let cg = cg_windows();
    let current = private::current_spaces();
    type Job = (i32, u64, (Vec<u32>, HashSet<u32>), Vec<(u32, SendElem)>);
    let mut jobs: Vec<Job> = CACHE.with_borrow_mut(|cache| {
        pids.into_iter()
            .filter_map(|p| {
                let job = cache.begin_refresh(p)?;
                Some((
                    p,
                    job,
                    candidate_ids(&cg, p, current.as_ref()),
                    cache.known_elements(p),
                ))
            })
            .collect()
    });
    if jobs.is_empty() {
        return;
    }
    // 窗口都已有缓存元素的进程扫描最快，先做，避免被需要远程令牌扫描的进程耗尽本轮预算。
    jobs.sort_by_key(|(_, _, (ids, local), known)| {
        ids.iter()
            .any(|id| !local.contains(id) && !known.iter().any(|(k, _)| k == id))
    });
    std::thread::spawn(move || {
        let deadline = Instant::now() + ROUND_BUDGET;
        let results: Vec<(u64, PidScan<SendElem>)> = jobs
            .into_iter()
            .map(|(pid, job, (ids, local), known)| {
                (job, scan_pid(&RealAx, pid, &ids, &local, &known, deadline))
            })
            .collect();
        mainq::run(move || {
            // 本轮预算没轮到的进程排进下一轮；每轮至少扫描一个进程，因此会结束。
            let mut skipped = Vec::new();
            let changed = CACHE.with_borrow_mut(|cache| {
                results.into_iter().fold(false, |acc, (job, scan)| {
                    if !scan.attempted {
                        skipped.push(scan.pid);
                    }
                    cache.merge(job, scan) | acc
                })
            });
            if changed {
                tracking::note_change();
            }
            if !skipped.is_empty() {
                refresh_window_info(skipped);
            }
        });
    });
}

/// 在调用线程上按同样的预算刷新这些进程的窗口信息并直接合并（选中其他桌面窗口时补扫，及测试）。必须在主线程调用。
pub fn refresh_window_info_blocking(pids: &[i32]) {
    let cg = cg_windows();
    let current = private::current_spaces();
    let deadline = Instant::now() + ROUND_BUDGET;
    for &pid in pids {
        let known = CACHE.with_borrow(|c| c.known_elements(pid));
        let (ids, local) = candidate_ids(&cg, pid, current.as_ref());
        let scan = scan_pid(&RealAx, pid, &ids, &local, &known, deadline);
        CACHE.with_borrow_mut(|cache| {
            cache.merge_blocking(scan);
        });
    }
}

/// 窗口所在进程：先查缓存，再查 CGWindowList。
fn window_pid(wid: u32) -> Option<i32> {
    CACHE
        .with_borrow(|c| c.get(wid).map(|e| e.pid))
        .or_else(|| {
            cg_windows()
                .into_iter()
                .find(|w| w.id == wid)
                .map(|w| w.pid)
        })
}

/// 窗口的 AX 元素与桌面归属；缓存未命中时先阻塞补扫一次该进程。
fn window_element(wid: u32, pid: i32) -> Option<(SendElem, Option<bool>)> {
    let get = || CACHE.with_borrow(|c| c.get(wid).map(|e| (e.elem.clone(), e.on_current_desktop)));
    get().or_else(|| {
        refresh_window_info_blocking(&[pid]);
        get()
    })
}

/// 把进程切到前台（设置应用元素的 AXFrontmost），返回设置是否成功。
fn bring_app_front(pid: i32) -> bool {
    // SAFETY: 为有效进程号创建应用元素，并写入布尔属性 AXFrontmost。
    let app = unsafe { AXUIElement::new_application(pid) };
    ax::set_bool(&app, "AXFrontmost", true)
}

/// 执行 AX 动作（如 AXRaise、AXPress），成功返回 true。
fn press(element: &AXUIElement, action: &str) -> bool {
    // SAFETY: 动作名为有效 CFString。
    unsafe {
        element.perform_action(&CFString::from_str(action))
            == objc2_application_services::AXError::Success
    }
}

/// 切换到列表项：窗口先取消最小化、取消应用隐藏，在当前桌面时 AXRaise 后激活应用，否则用私有接口切到它所在的桌面再 AXRaise；
/// 无窗口应用直接激活该进程。找不到窗口时返回 `Gone`，激活应用或切换桌面的调用失败时返回 `Os`。必须在主线程调用。
pub fn activate(item: &ItemId) -> Result<(), PlatformError> {
    let wid = match item {
        ItemId::App(pid) => {
            let pid = *pid as i32;
            let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
                .ok_or(PlatformError::Gone)?;
            app.unhide();
            // 没有窗口的应用（例如关掉主窗口的微信）：按“再次打开”处理，应用收到 reopen 后显示主窗口并到前台，
            // 与点 Dock 图标的效果相同；只设前台不会让它重新显示窗口。打不开时退回只切到前台。
            let Some(url) = app.bundleURL() else {
                return if bring_app_front(pid) {
                    Ok(())
                } else {
                    Err(PlatformError::Os("激活应用失败（AXFrontmost）".into()))
                };
            };
            let block = RcBlock::new(move |opened: *mut NSRunningApplication, _e: *mut NSError| {
                if opened.is_null() {
                    mainq::run(move || {
                        if !bring_app_front(pid) {
                            log::warn!("switcher: 再次打开与激活应用 {pid} 都失败");
                        }
                    });
                }
            });
            NSWorkspace::sharedWorkspace().openApplicationAtURL_configuration_completionHandler(
                &url,
                &NSWorkspaceOpenConfiguration::configuration(),
                Some(&block),
            );
            return Ok(());
        }
        ItemId::Window(key) => *key as u32,
    };
    let pid = window_pid(wid).ok_or(PlatformError::Gone)?;
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .ok_or(PlatformError::Gone)?;
    if app.isHidden() {
        app.unhide();
    }
    let (elem, on_current) = window_element(wid, pid).ok_or(PlatformError::Gone)?;
    if ax::bool_attr(&elem.0, "AXMinimized") {
        ax::set_bool(&elem.0, "AXMinimized", false);
    }
    if on_current == Some(true) {
        let raised = press(&elem.0, "AXRaise");
        if !bring_app_front(pid) {
            return Err(PlatformError::Os("激活应用失败（AXFrontmost）".into()));
        }
        if !raised && !focused_is(pid, wid) {
            return Err(PlatformError::Os(format!(
                "AXRaise 失败，窗口 {wid} 不在应用最前"
            )));
        }
    } else {
        let err = private::focus_window(pid, wid);
        if err != 0 {
            return Err(PlatformError::Os(format!(
                "切换到其他桌面的窗口失败（{err}）"
            )));
        }
        if !press(&elem.0, "AXRaise") && !focused_is(pid, wid) {
            return Err(PlatformError::Os(format!(
                "AXRaise 失败，窗口 {wid} 不在应用最前"
            )));
        }
    }
    Ok(())
}

/// 进程 `pid` 的焦点窗口是否为 `wid`：AXRaise 失败时用来确认目标窗口本来就在该应用最前（仍算切换成功）。
fn focused_is(pid: i32, wid: u32) -> bool {
    // SAFETY: 为进程号创建应用元素，进程不存在时属性读取失败。
    let app = unsafe { AXUIElement::new_application(pid) };
    ax::element_attr(&app, "AXFocusedWindow").and_then(|w| private::window_id(&w)) == Some(wid)
}

/// 切换器内的操作：W 关闭窗口、M 切换最小化、F 切换全屏、Q 退出该进程、H 切换应用隐藏。不适用的组合返回 `Unsupported`。必须在主线程调用。
pub fn perform(action: ActionKey, item: &ItemId) -> Result<(), PlatformError> {
    let (pid, wid) = match item {
        ItemId::App(pid) => (*pid as i32, None),
        ItemId::Window(key) => {
            let wid = *key as u32;
            (window_pid(wid).ok_or(PlatformError::Gone)?, Some(wid))
        }
    };
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .ok_or(PlatformError::Gone)?;
    match action {
        ActionKey::Quit => {
            return if app.terminate() {
                Ok(())
            } else {
                Err(PlatformError::Os("应用拒绝退出".into()))
            };
        }
        ActionKey::Hide => {
            // 返回值只表示请求是否发出：实测对其他应用 hide() 返回 false 时应用仍会隐藏，因此只记日志。
            let ok = if app.isHidden() {
                app.unhide()
            } else {
                app.hide()
            };
            if !ok {
                log::info!("隐藏或显示应用 {pid} 的请求返回 false");
            }
            return Ok(());
        }
        _ => {}
    }
    let Some(wid) = wid else {
        return Err(PlatformError::Unsupported(
            tabtile_core::i18n::WINDOWLESS_ACTION,
        ));
    };
    let (elem, _) = window_element(wid, pid).ok_or(PlatformError::Gone)?;
    let toggle = |name: &str| {
        let on = ax::bool_attr(&elem.0, name);
        if ax::set_bool(&elem.0, name, !on) {
            Ok(())
        } else {
            Err(PlatformError::Unsupported(
                tabtile_core::i18n::UNSUPPORTED_ACTION,
            ))
        }
    };
    match action {
        ActionKey::Close => {
            let button = ax::element_attr(&elem.0, "AXCloseButton").ok_or(
                PlatformError::Unsupported(tabtile_core::i18n::NO_CLOSE_BUTTON),
            )?;
            if !press(&button, "AXPress") {
                return Err(PlatformError::Gone);
            }
            // 应用同步处理关闭按钮。窗口原本在当前桌面、按完后 AXWindows 读取成功且已没有它时，确认关闭：
            // 应用可能留着关闭的窗口对象（元素仍可读、CGWindowList 仍列出），靠后台扫描判断会把它当成其他桌面的窗口。
            // 其他桌面的窗口本来就不在 AXWindows 里、读取失败或弹出保存提示时都不确认，交给后台扫描。
            let on_current = CACHE.with_borrow(|c| {
                c.get(wid)
                    .is_some_and(|i| i.on_current_desktop == Some(true))
            });
            // SAFETY: 为进程号创建应用元素，进程不存在时读取失败。
            let app = SendElem(unsafe { AXUIElement::new_application(pid) });
            let gone = on_current
                && RealAx.windows(&app).is_ok_and(|ws| {
                    let ids: Vec<Option<u32>> =
                        ws.iter().map(|w| private::window_id(&w.0)).collect();
                    close_confirmed(&ids, wid)
                });
            if gone {
                CACHE.with_borrow_mut(|c| c.mark_closed(pid, wid));
            }
            Ok(())
        }
        ActionKey::Minimize => toggle("AXMinimized"),
        ActionKey::Fullscreen => toggle("AXFullScreen"),
        ActionKey::Quit | ActionKey::Hide => unreachable!("已在上面处理"),
    }
}

/// 按完关闭按钮后的 AXWindows 是否确认 `wid` 已关闭：每个元素的窗口号都读到了，且其中没有 `wid`。
/// 有读不到窗口号的元素时它可能就是目标（例如弹出了保存提示），结果未明，不确认。
fn close_confirmed(listed: &[Option<u32>], wid: u32) -> bool {
    listed.iter().all(Option::is_some) && !listed.contains(&Some(wid))
}

/// 测试与诊断用：用远程令牌为进程 `pid` 依次创建编号 `0..count` 的元素（不读取属性），返回每次创建的耗时。可在任意线程调用。
pub fn remote_token_create_times(pid: i32, count: u32) -> Vec<Duration> {
    (0..count)
        .map(|token| {
            let start = Instant::now();
            drop(private::remote_element(pid, token));
            start.elapsed()
        })
        .collect()
}

/// 测试与诊断用：窗口信息缓存中是否有该窗口。
pub fn ax_cache_contains(window_id: u32) -> bool {
    CACHE.with_borrow(|c| c.get(window_id).is_some())
}

/// 应用退出：删除该进程的缓存。
pub(crate) fn forget_pid(pid: i32) {
    CACHE.with_borrow_mut(|c| c.forget_pid(pid));
    // 缩略图缓存只保留仍存在的窗口（退出应用的窗口已不在窗口列表里）。
    let alive: HashSet<u32> = cg_windows().iter().map(|w| w.id).collect();
    super::thumbs::retain(|w| alive.contains(&w));
}

/// Space 变化：旧的桌面归属与最近焦点作废，然后在后台刷新全部普通应用。最近焦点由调用方按当前实际焦点重新记录。
pub(crate) fn on_space_changed() {
    CACHE.with_borrow_mut(|c| c.space_changed());
    LAST_FOCUS.set(None);
    refresh_regular_apps();
}

/// 在后台刷新全部普通应用（启动时预热缓存、Space 变化后）。
pub(crate) fn refresh_regular_apps() {
    refresh_window_info(regular_apps().into_keys().collect());
}

#[cfg(test)]
mod tests {
    use super::{close_confirmed, matching_window, pick_focused, sort_by_screen};

    #[test]
    fn drag_fallback_only_accepts_the_window_under_the_pointer() {
        let id = |n: &u32| Some(*n);
        assert_eq!(
            matching_window(7, Some(7), || panic!("无需枚举"), id),
            Some(7)
        );
        assert_eq!(
            matching_window(7, Some(6), || Some(vec![6, 7]), id),
            Some(7)
        );
        assert_eq!(matching_window(7, None, || Some(vec![7]), id), Some(7));
        assert_eq!(matching_window(7, Some(6), || Some(vec![6, 8]), id), None);
        assert_eq!(matching_window(7, Some(6), || None, id), None);
    }

    #[test]
    fn pick_focused_rules() {
        // 快照中的 (窗口号, 进程号)；屏上从前到后为 21、12、11（13 不在屏上）。
        let windows = [(11, 7), (12, 7), (21, 8), (13, 7)];
        let on_screen = [21, 12, 11];
        // 前台进程在屏上最靠前的窗口优先：焦点通知可能还没到（刚点了同一应用的另一个窗口）。
        assert_eq!(
            pick_focused(Some(11), Some(7), &windows, Some(&on_screen)),
            Some(12)
        );
        assert_eq!(
            pick_focused(None, Some(7), &windows, Some(&on_screen)),
            Some(12)
        );
        // 屏上列表取到了、前台进程在当前桌面没有可见窗口：为 None，不拿其他桌面的旧焦点代替。
        assert_eq!(pick_focused(Some(13), Some(7), &windows, Some(&[21])), None);
        // 屏上列表取不到时才用最近焦点（仍须属于前台进程且在快照里）。
        assert_eq!(pick_focused(Some(13), Some(7), &windows, None), Some(13));
        assert_eq!(pick_focused(Some(21), Some(7), &windows, None), None);
        assert_eq!(pick_focused(Some(99), Some(7), &windows, None), None);
        assert_eq!(
            pick_focused(Some(11), None, &windows, Some(&on_screen)),
            None
        );
    }

    #[test]
    fn screen_order_puts_visible_windows_front_to_back() {
        // 全量枚举的顺序 [1, 3, 9, 2] 不反映前后；屏上从前到后为 [1, 2, 3]，9 不在屏上（其他桌面或最小化）。
        let mut keys = vec![1u64, 3, 9, 2];
        sort_by_screen(&mut keys, |k| *k, &[1, 2, 3]);
        assert_eq!(keys, [1, 2, 3, 9]);
    }

    #[test]
    fn close_confirmed_needs_every_id() {
        // 按完关闭按钮后的 AXWindows 窗口号（读不到为 None）。
        assert!(close_confirmed(&[Some(1)], 2), "读全且只剩 1：确认关闭");
        assert!(!close_confirmed(&[Some(1), Some(2)], 2), "仍在");
        assert!(
            !close_confirmed(&[Some(1), None], 2),
            "有读不到的元素，可能就是目标"
        );
        assert!(close_confirmed(&[], 2), "读全且一个都不剩");
    }
}
