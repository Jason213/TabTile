//! 按住修饰键、移动鼠标来移动 / 调整窗口（悬停模式）。一次按住的规则由核心 `Hover` 判定，这里只采集事件、读写窗口。
//!
//! - 修饰键：`NSEvent` 全局 `flagsChanged` 监听。它在辅助功能授权下可用、不阻塞系统事件流，不需要“输入监控”权限。
//! - 鼠标与按键：会话级 CGEventTap（无按键移动、按键按下、各鼠标键按下与按着键的移动），只观察、一律放行；
//!   平时停用，只在 `Hover::listening()` 时启用。TabTile 自己的 Carbon 热键另由 `hotkey` 模块通知放弃。
//! - 光标下的窗口：在临时线程里查，结果经主队列交回；请求后超过 `LOOKUP_TIMEOUT` 才回来的按超时放弃（目标应用无响应）。
//!   监听回调与主线程都不等待目标应用。不改系统级 AX 元素的超时：那会改掉本进程全部 AX 请求的全局超时。
//! - 写外框：专用写入线程按 `DRAG_APPLY_MS` 合并写入。

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags, NSScreen, NSWindow};
use objc2_application_services::AXUIElement;
use objc2_core_foundation::{
    CFMachPort, CFRetained, CFRunLoop, CFString, CGPoint, CGSize, kCFRunLoopCommonModes,
};
use objc2_core_graphics::{
    CGEvent, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy,
    CGEventType,
};
use tabtile_core::drag::{
    DRAG_APPLY_MS, Drag, DragKind, DragSettings, Grip, Hover, HoverStep, anchored,
};
use tabtile_core::shortcut::Mods;

use super::windows::SendElem;
use super::{ax, bundle_id, mainq, now_ms, record, session, to_rect, windows};
use crate::{DragPolicy, Rect};

/// 查光标下窗口的结果最晚多久内有效：目标应用无响应时，晚于此的结果按超时放弃。
const LOOKUP_TIMEOUT: Duration = Duration::from_millis(250);
/// 写入线程对目标窗口与应用元素设置的 AX 消息超时（秒）。
const WRITE_TIMEOUT_SECS: f32 = 0.25;

/// 进行中的拖动（主线程）：核心计算与最近一次交给写入线程的外框。
struct Active {
    drag: Drag,
    last: Rect,
}

/// 查到的光标下窗口。
struct Found {
    win: SendElem,
    pid: i32,
    frame: Rect,
    bundle: String,
    fullscreen: bool,
    /// 能否调整大小（AX 尺寸可写；只在调整大小时查询，移动时为 false）。
    resizable: bool,
}

thread_local! {
    static POLICY: RefCell<Option<DragPolicy>> = const { RefCell::new(None) };
    static MONITOR: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
    static TAP: RefCell<Option<CFRetained<CFMachPort>>> = const { RefCell::new(None) };
    static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) };
    /// 一次按住的状态机；未启用时为 `None`。
    static HOVER: RefCell<Option<Hover>> = const { RefCell::new(None) };
    /// 最近一次鼠标移动的位置（全局坐标，左上角为原点）。
    static LAST: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
}

/// 设置策略（主线程）。两组修饰键与当前相同时只更新策略（忽略列表等），保留进行中的按住与拖动：
/// 常驻程序在录制结束等时机会重新下发同样的策略，不能让稳定期从头计时。修饰键变化时先结束进行中的拖动，
/// 按新策略重新判定；`None` 时停止监听。
pub(crate) fn set_policy(policy: Option<DragPolicy>) {
    let mods = |p: &Option<DragPolicy>| p.as_ref().map(|p| (p.move_mods, p.resize_mods));
    let same = POLICY.with_borrow(|old| mods(old)) == mods(&policy);
    let on = policy.is_some();
    POLICY.with_borrow_mut(|p| *p = policy);
    if same {
        return;
    }
    abort();
    let hover = POLICY.with_borrow(|p| {
        p.as_ref().map(|p| {
            Hover::new(DragSettings {
                enabled: true,
                move_mods: p.move_mods,
                resize_mods: p.resize_mods,
            })
        })
    });
    HOVER.with_borrow_mut(|h| *h = hover);
    if on {
        install_monitor();
        let flags = NSEvent::modifierFlags_class();
        step(|h| h.mods(mods_of(flags), now_ms()));
    } else {
        MONITOR.with_borrow_mut(|m| {
            if let Some(m) = m.take() {
                // SAFETY: m 为 addGlobalMonitor 返回的监听对象。
                unsafe { NSEvent::removeMonitor(&m) };
            }
        });
    }
    update_tap();
}

/// 放弃这次按住（主线程）：TabTile 自己的快捷键触发时由 `hotkey` 调用；已抓住时窗口停在当前位置。
pub(crate) fn abandon() {
    step(Hover::abandon);
    update_tap();
}

/// 安装修饰键全局监听（已安装时什么也不做）。
fn install_monitor() {
    MONITOR.with_borrow_mut(|m| {
        if m.is_some() {
            return;
        }
        let block = RcBlock::new(|e: NonNull<NSEvent>| {
            // SAFETY: 系统传入的事件在回调期间有效。
            let flags = unsafe { e.as_ref() }.modifierFlags();
            step(|h| h.mods(mods_of(flags), now_ms()));
            update_tap();
        });
        *m = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
            NSEventMask::FlagsChanged,
            &block,
        );
        if m.is_none() {
            log::warn!("drag: 无法监听修饰键变化");
        }
    });
}

/// `NSEvent` 的修饰键标志换算为 `Mods`（只取 ⌃⌥⇧⌘，⇪ 与 fn 不计入）。
pub(crate) fn mods_of(f: NSEventModifierFlags) -> Mods {
    Mods {
        ctrl: f.contains(NSEventModifierFlags::Control),
        alt: f.contains(NSEventModifierFlags::Option),
        shift: f.contains(NSEventModifierFlags::Shift),
        cmd: f.contains(NSEventModifierFlags::Command),
    }
}

/// 把一次输入交给 `Hover` 并处理它返回的步骤；未启用时什么也不做。
fn step(input: impl FnOnce(&mut Hover) -> HoverStep) {
    let s = HOVER.with_borrow_mut(|h| h.as_mut().map_or(HoverStep::Idle, input));
    handle(s);
}

/// 处理 `Hover` 返回的步骤。
fn handle(s: HoverStep) {
    match s {
        HoverStep::Idle => {}
        HoverStep::Grab { id, kind, x, y } => request(id, kind, x, y),
        HoverStep::Follow => follow(),
        HoverStep::End => finish(),
    }
}

/// 按需启用或停用鼠标监听：`Hover` 有尚未结束的按住时启用。
fn update_tap() {
    let want = listening();
    TAP.with_borrow_mut(|slot| {
        if want && slot.is_none() {
            *slot = create_tap();
        }
        if let Some(tap) = slot.as_ref() {
            CGEvent::tap_enable(tap, want);
        }
    });
}

/// 是否有尚未结束的按住（主线程）：悬停聚焦这时不切换窗口。
pub(crate) fn listening() -> bool {
    HOVER.with_borrow(|h| h.as_ref().is_some_and(Hover::listening))
}

/// 创建鼠标监听（无按键移动、按键按下、各鼠标键按下与按着键的移动），创建即为启用状态（只在需要启用时创建）。
/// 只观察、不吞事件；没有辅助功能权限时返回 None。
fn create_tap() -> Option<CFRetained<CFMachPort>> {
    let mask = (1u64 << CGEventType::MouseMoved.0)
        | (1 << CGEventType::KeyDown.0)
        | (1 << CGEventType::LeftMouseDown.0)
        | (1 << CGEventType::RightMouseDown.0)
        | (1 << CGEventType::OtherMouseDown.0)
        | (1 << CGEventType::LeftMouseDragged.0)
        | (1 << CGEventType::RightMouseDragged.0)
        | (1 << CGEventType::OtherMouseDragged.0);
    // SAFETY: 回调为静态函数，不使用 user_info。
    let tap = unsafe {
        CGEvent::tap_create(
            CGEventTapLocation::SessionEventTap,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::Default,
            mask,
            Some(on_tap),
            std::ptr::null_mut(),
        )
    };
    let Some(tap) = tap else {
        log::error!("drag: 创建鼠标拦截失败（需要辅助功能权限）");
        return None;
    };
    let source = CFMachPort::new_run_loop_source(None, Some(&tap), 0)?;
    let main = CFRunLoop::main()?;
    // SAFETY: kCFRunLoopCommonModes 是系统常量。
    main.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
    Some(tap)
}

/// 鼠标监听回调（主线程）：无按键的移动交给 `Hover::moved`（用事件自带的修饰键复核）；按键按下、鼠标键按下与
/// 按着鼠标键的移动（如按住修饰键前已开始拖文件）按放弃处理。事件一律原样放行。
unsafe extern "C-unwind" fn on_tap(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _user: *mut c_void,
) -> *mut CGEvent {
    let pass = event.as_ptr();
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        // 本模块自己停用监听时系统也会发来这一通知：只在此刻本应启用时重新启用并记日志，
        // 不能在这里再调用停用，否则停用与通知互相触发，形成循环。
        if listening() {
            log::warn!("drag: 鼠标拦截被系统停用（{kind:?}），已重新启用");
            TAP.with_borrow(|t| {
                if let Some(t) = t {
                    CGEvent::tap_enable(t, true);
                }
            });
        }
        return pass;
    }
    // SAFETY: event 在回调期间有效。
    let e = unsafe { event.as_ref() };
    if kind == CGEventType::MouseMoved {
        let at = CGEvent::location(Some(e));
        let (x, y) = (at.x.round() as i32, at.y.round() as i32);
        let mods = session::mods_of(CGEvent::flags(Some(e)));
        let now = now_ms();
        let s = HOVER.with_borrow_mut(|h| {
            h.as_mut()
                .map_or(HoverStep::Idle, |h| h.moved(x, y, mods, now))
        });
        // 复核不符而结束：修饰键在这次移动之前就已松开，窗口停在上一次的位置。
        if s != HoverStep::End {
            LAST.set((x, y));
        }
        handle(s);
    } else {
        step(Hover::abandon);
    }
    update_tap();
    pass
}

/// 此刻不能抓窗口的原因：正在录制快捷键，或切换器显示中。
fn blocked() -> Option<&'static str> {
    if record::active() {
        Some("recording")
    } else if session::active() {
        Some("session")
    } else {
        None
    }
}

/// AppKit 用主屏左下角作原点。用起点的实际鼠标命中窗口号，避免按矩形猜测时穿透遮挡或抓到透明浮层。
fn window_number_at(x: i32, y: i32) -> Option<u32> {
    let mtm = MainThreadMarker::new()?;
    let height = NSScreen::screens(mtm).iter().next()?.frame().size.height;
    let point = CGPoint::new(f64::from(x), height - f64::from(y));
    let number = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(point, 0, mtm);
    u32::try_from(number).ok().filter(|&id| id != 0)
}

/// 判定起点 (x, y) 下的窗口：录制快捷键或切换器显示中直接放弃；否则在临时线程里查，结果经主队列交回 `on_found`。
fn request(id: u32, kind: DragKind, x: i32, y: i32) {
    if let Some(reason) = blocked() {
        log::info!("drag: skip {reason}");
        HOVER.with_borrow_mut(|h| {
            if let Some(h) = h.as_mut() {
                h.grabbed(id, false);
            }
        });
        return;
    }
    let asked = Instant::now();
    let wid = window_number_at(x, y);
    std::thread::spawn(move || {
        let found = lookup(x, y, kind, wid, asked + LOOKUP_TIMEOUT);
        mainq::run(move || on_found(id, kind, (x, y), asked, found));
    });
}

/// 判定结果回到主线程。先按此刻实际按住的修饰键复核（全局监听的通知异步送达，可能晚于结果）：按住已变化时，
/// `grabbed` 拒收、丢弃结果。之后开始录制、切换器显示中、超时或窗口不可拖动时放弃；否则以起点开始拖动并追上光标。
fn on_found(
    id: u32,
    kind: DragKind,
    (x, y): (i32, i32),
    asked: Instant,
    found: Result<Found, &'static str>,
) {
    let flags = NSEvent::modifierFlags_class();
    step(|h| h.mods(mods_of(flags), now_ms()));
    let found = if let Some(reason) = blocked() {
        Err(reason)
    } else if asked.elapsed() > LOOKUP_TIMEOUT {
        Err("timeout")
    } else {
        found.and_then(|f| {
            let ignored = POLICY.with_borrow(|p| {
                p.as_ref().is_some_and(|p| {
                    p.ignored_apps
                        .iter()
                        .any(|a| a.eq_ignore_ascii_case(&f.bundle))
                })
            });
            if f.fullscreen {
                Err("fullscreen")
            } else if ignored {
                Err("ignored")
            } else if kind == DragKind::Resize && !f.resizable {
                // 不能调整大小的窗口：写尺寸被拒后只剩写位置，窗口会被移动。
                Err("fixed")
            } else {
                Ok(f)
            }
        })
    };
    let current =
        HOVER.with_borrow_mut(|h| h.as_mut().is_some_and(|h| h.grabbed(id, found.is_ok())));
    if !current {
        // 上面的复核可能已结束或换了这次按住：监听的启停跟着同步。
        update_tap();
        return;
    }
    match found {
        Err(reason) => log::info!("drag: skip {reason}"),
        Ok(f) => {
            let name = match kind {
                DragKind::Move => "move",
                DragKind::Resize => "resize",
            };
            log::info!(
                "drag: start kind={name} app={} frame={:?}",
                f.bundle,
                f.frame
            );
            let drag = Drag::begin(kind, f.frame, x, y);
            send(Op::Begin {
                win: f.win,
                pid: f.pid,
                kind,
                grip: drag.grip(),
            });
            ACTIVE.with_borrow_mut(|a| {
                *a = Some(Active {
                    drag,
                    last: f.frame,
                });
            });
            follow();
        }
    }
    update_tap();
}

/// 已抓住：按最近一次光标位置算出新外框，有变化时交给写入线程。
fn follow() {
    let (x, y) = LAST.get();
    ACTIVE.with_borrow_mut(|a| {
        if let Some(a) = a.as_mut() {
            let r = a.drag.frame_at(x, y);
            if r != a.last {
                a.last = r;
                send(Op::Frame(r));
            }
        }
    });
}

/// 已抓住的拖动结束：按最近一次光标位置写最终外框。
fn finish() {
    if let Some(a) = ACTIVE.with_borrow_mut(Option::take) {
        let (x, y) = LAST.get();
        let r = a.drag.frame_at(x, y);
        send(Op::End(r));
        log::info!("drag: end frame={r:?}");
    }
}

/// 结束进行中的拖动（策略变化、关闭）：保留已写入的外框；没有拖动时什么也不做。
fn abort() {
    if let Some(a) = ACTIVE.with_borrow_mut(Option::take) {
        send(Op::End(a.last));
        log::info!("drag: aborted");
    }
}

/// 查 (x, y) 处的窗口（在临时线程里调用：目标应用无响应时会一直等到 AX 默认超时，结果由 `on_found` 按超时放弃）。`kind` 为调整大小时才查询能否调整大小。
///
/// # Errors
/// 不是普通窗口（桌面、菜单栏、程序坞等）时为 `no-window`，属于本进程时为 `own`。
fn lookup(
    x: i32,
    y: i32,
    kind: DragKind,
    wid: Option<u32>,
    deadline: Instant,
) -> Result<Found, &'static str> {
    let direct = ax::window_at(x, y)
        .ok_or("no-window")
        .and_then(|win| describe(win, kind));
    if !matches!(direct, Err("no-window")) {
        return direct;
    }
    // 微信等应用的系统级 AX 查询可能失败。仅从命中窗口的所属进程找回同一窗口，
    // 不用当前焦点替代鼠标下的窗口，也不延长本次按住的查询时限。
    let wid = wid.ok_or("no-window")?;
    let win = windows::drag_window(wid, deadline).ok_or("no-matching-window")?;
    let found = describe(win, kind)?;
    let r = found.frame;
    if !(r.x..r.right()).contains(&x) || !(r.y..r.bottom()).contains(&y) {
        return Err("window-moved");
    }
    log::info!("drag: matched window by id={wid}");
    Ok(found)
}

fn describe(win: CFRetained<AXUIElement>, kind: DragKind) -> Result<Found, &'static str> {
    let pid = ax::pid(&win).ok_or("no-window")?;
    if pid == std::process::id() as i32 {
        return Err("own");
    }
    let (origin, size) = ax::frame(&win).ok_or("no-window")?;
    Ok(Found {
        fullscreen: ax::bool_attr(&win, "AXFullScreen"),
        resizable: kind == DragKind::Resize && ax::is_settable(&win, "AXSize"),
        frame: to_rect(origin, size),
        bundle: bundle_id(pid),
        win: SendElem(win),
        pid,
    })
}

/// 交给写入线程的操作。
enum Op {
    /// 开始拖动：提到最前、设为焦点，临时关闭应用的 `AXEnhancedUserInterface`。
    Begin {
        win: SendElem,
        pid: i32,
        kind: DragKind,
        grip: Grip,
    },
    /// 拖动中的目标外框（可合并，只写最新的）。
    Frame(Rect),
    /// 结束：写最终外框并恢复 `AXEnhancedUserInterface`。
    End(Rect),
}

/// 写入线程上的当前目标。
struct Target {
    win: SendElem,
    app: SendElem,
    kind: DragKind,
    grip: Grip,
    enhanced: bool,
}

impl Target {
    /// 准备写入：设置消息超时，提到最前并设为焦点（与点击它的效果一样），临时关闭 `AXEnhancedUserInterface`
    /// （开着时系统把每次写入做成动画，后续写入被丢弃，见 `set_frame`）。
    fn begin(win: SendElem, pid: i32, kind: DragKind, grip: Grip) -> Target {
        // SAFETY: 为任意 pid 创建应用元素是安全的；进程不存在时后续写入失败。
        let app = SendElem(unsafe { AXUIElement::new_application(pid) });
        // SAFETY: 只设置这两个元素自己的消息超时。
        unsafe {
            let _ = win.0.set_messaging_timeout(WRITE_TIMEOUT_SECS);
            let _ = app.0.set_messaging_timeout(WRITE_TIMEOUT_SECS);
            let _ = win.0.perform_action(&CFString::from_str("AXRaise"));
        }
        ax::set_bool(&app.0, "AXFrontmost", true);
        let enhanced = ax::bool_attr(&app.0, "AXEnhancedUserInterface");
        if enhanced {
            ax::set_bool(&app.0, "AXEnhancedUserInterface", false);
        }
        Target {
            win,
            app,
            kind,
            grip,
            enhanced,
        }
    }

    fn apply(&self, r: Rect) {
        let position = |x: i32, y: i32| {
            ax::set_position(&self.win.0, CGPoint::new(f64::from(x), f64::from(y)))
        };
        if self.kind == DragKind::Move {
            position(r.x, r.y);
            return;
        }
        let resize = || {
            let wrote = ax::set_size(
                &self.win.0,
                CGSize {
                    width: f64::from(r.w),
                    height: f64::from(r.h),
                },
            );
            ax::size(&self.win.0)
                .map(|s| (s.width.round() as i32, s.height.round() as i32))
                .or(wrote.then_some((r.w, r.h)))
        };
        apply_resize(r, self.grip, resize, position);
    }

    /// 结束：恢复 `AXEnhancedUserInterface`。
    fn finish(self) {
        if self.enhanced {
            ax::set_bool(&self.app.0, "AXEnhancedUserInterface", true);
        }
    }
}

fn apply_resize(
    r: Rect,
    grip: Grip,
    mut resize: impl FnMut() -> Option<(i32, i32)>,
    mut position: impl FnMut(i32, i32) -> bool,
) {
    let Some(mut p) = anchored(r, grip, resize()) else {
        return;
    };
    // 贴底或贴右时，有些应用先按旧原点限制尺寸。仅在上边或左边未能外扩时
    // 先腾出空间再重试一次，另一轴仍以实际尺寸为准，避免越过最小尺寸时带动对边。
    let room = (r.x.min(p.x), r.y.min(p.y));
    if room != (p.x, p.y) && position(room.0, room.1) {
        p = anchored(r, grip, resize()).unwrap_or(p);
        if (p.x, p.y) == room {
            return;
        }
    }
    position(p.x, p.y);
}

/// 把操作交给写入线程（首次调用时启动它）。
fn send(op: Op) {
    static WRITER: OnceLock<Mutex<Sender<Op>>> = OnceLock::new();
    let tx = WRITER.get_or_init(|| {
        let (tx, rx) = channel();
        std::thread::spawn(move || write_loop(&rx));
        Mutex::new(tx)
    });
    let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(op);
}

/// 写入线程：一次取走全部积压的操作，`Frame` 只保留最新的一个；写过一次拖动中的外框后至少间隔 `DRAG_APPLY_MS`。
fn write_loop(rx: &Receiver<Op>) {
    let mut cur: Option<Target> = None;
    while let Ok(first) = rx.recv() {
        let mut pending = None;
        for op in std::iter::once(first).chain(rx.try_iter()) {
            match op {
                Op::Begin {
                    win,
                    pid,
                    kind,
                    grip,
                } => {
                    if let Some(t) = cur.take() {
                        t.finish();
                    }
                    cur = Some(Target::begin(win, pid, kind, grip));
                    pending = None;
                }
                Op::Frame(r) => pending = Some(r),
                Op::End(r) => {
                    if let Some(t) = cur.take() {
                        t.apply(r);
                        t.finish();
                    }
                    pending = None;
                }
            }
        }
        if let (Some(t), Some(r)) = (cur.as_ref(), pending) {
            t.apply(r);
            std::thread::sleep(Duration::from_millis(DRAG_APPLY_MS));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tabtile_core::drag::grip_at;

    // 模拟窗口只接受从当前原点到屏幕右下角的空间。
    fn resize_at_screen_edge(start: Rect, grip: Grip, r: Rect) -> Rect {
        let frame = Cell::new(start);
        apply_resize(
            r,
            grip,
            || {
                let current = frame.get();
                let w = r.w.min(start.right() - current.x);
                let h = r.h.min(start.bottom() - current.y);
                frame.set(Rect { w, h, ..current });
                Some((w, h))
            },
            |x, y| {
                frame.set(Rect {
                    x,
                    y,
                    ..frame.get()
                });
                true
            },
        );
        frame.get()
    }

    #[test]
    fn grow_up_from_screen_bottom_while_shrinking_width() {
        let start = Rect {
            x: 0,
            y: 293,
            w: 1685,
            h: 801,
        };
        let r = Rect {
            x: 0,
            y: 126,
            w: 1635,
            h: 968,
        };
        let grip = grip_at(start, start.right() - 1, start.y);
        assert_eq!(resize_at_screen_edge(start, grip, r), r);
    }

    #[test]
    fn grow_up_and_left_from_bottom_right() {
        let start = Rect {
            x: 300,
            y: 200,
            w: 500,
            h: 400,
        };
        let r = Rect {
            x: 100,
            y: 80,
            w: 700,
            h: 520,
        };
        let grip = grip_at(start, start.x, start.y);
        assert_eq!(resize_at_screen_edge(start, grip, r), r);
    }

    #[test]
    fn top_left_resize_respects_minimum_and_maximum_sizes() {
        let r = Rect {
            x: -100,
            y: 100,
            w: 700,
            h: 100,
        };
        let mut positions = Vec::new();
        let mut sizes = [(500, 200), (600, 200)].into_iter();
        apply_resize(
            r,
            grip_at(r, r.x, r.y),
            || sizes.next(),
            |x, y| {
                positions.push((x, y));
                true
            },
        );
        assert_eq!(positions, [(-100, 0), (0, 0)]);
    }

    #[test]
    fn shrinking_past_minimum_never_moves_the_opposite_edges() {
        let r = Rect {
            x: 200,
            y: 150,
            w: 150,
            h: 100,
        };
        let mut calls = 0;
        apply_resize(
            r,
            grip_at(r, r.x, r.y),
            || {
                calls += 1;
                Some((300, 200))
            },
            |x, y| {
                assert_eq!((x, y), (50, 50));
                true
            },
        );
        assert_eq!(calls, 1);
    }

    #[test]
    fn failed_retry_restores_the_last_known_anchor() {
        let r = Rect {
            x: 10,
            y: 50,
            w: 600,
            h: 400,
        };
        let mut sizes = [(600, 300)].into_iter();
        let mut positions = Vec::new();
        apply_resize(
            r,
            grip_at(r, 310, r.y),
            || sizes.next(),
            |x, y| {
                positions.push((x, y));
                true
            },
        );
        assert_eq!(positions, [(10, 50), (10, 150)]);
    }
}
