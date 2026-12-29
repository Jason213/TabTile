//! 主运行循环按投递顺序执行任务，模态提示和菜单跟踪期间也能处理。
//! 主队列回调打开模态提示时不会重入同一队列，因此直接向运行循环的通用模式投递。

use std::cell::Cell;
use std::ffi::c_void;

use block2::RcBlock;
use objc2_core_foundation::{CFRunLoop, kCFRunLoopCommonModes};

#[repr(C)]
struct Queue {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *const Queue;
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_after_f(
        when: u64,
        queue: *const Queue,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
}

/// `dispatch_time` 的“现在”。
const DISPATCH_TIME_NOW: u64 = 0;

type Job = Box<dyn FnOnce() + Send>;

/// 全局队列到期回调，收回 `after` 交出的任务并转给主线程执行。
extern "C" fn trampoline(ctx: *mut c_void) {
    // SAFETY: ctx 来自 after 的 Box::into_raw，dispatch_after_f 只回调一次。
    let job = unsafe { Box::from_raw(ctx.cast::<Job>()) };
    run(*job);
}

/// 等待 `ms` 毫秒后把 `f` 投到主运行循环，模态提示或菜单跟踪不会阻塞到期投递。
pub(crate) fn after(ms: u64, f: impl FnOnce() + Send + 'static) {
    let job: Box<Job> = Box::new(Box::new(f));
    // SAFETY: 0、0 取得默认优先级的全局队列，任务所有权交给 trampoline，延迟按纳秒计。
    unsafe {
        dispatch_after_f(
            dispatch_time(DISPATCH_TIME_NOW, (ms * 1_000_000) as i64),
            dispatch_get_global_queue(0, 0),
            Box::into_raw(job).cast(),
            trampoline,
        )
    };
}

/// 异步在主线程执行一次 `f`。同一线程先投先执行，模态提示和菜单跟踪期间也可执行。
pub(crate) fn run(f: impl FnOnce() + Send + 'static) {
    if let Some(main) = CFRunLoop::main() {
        post_to(&main, f);
    }
}

/// 向 `target` 的通用模式投递一次性任务并唤醒运行循环，允许在嵌套循环中执行。
fn post_to(target: &CFRunLoop, f: impl FnOnce() + Send + 'static) {
    let job = Cell::new(Some(f));
    let block = RcBlock::new(move || {
        if let Some(f) = job.take() {
            f();
        }
    });
    // SAFETY: 通用模式为系统常量；运行循环复制并仅在所属线程调用 block，捕获的任务可跨线程转移。
    unsafe {
        target.perform_block(kCFRunLoopCommonModes.map(AsRef::as_ref), Some(&block));
    }
    target.wake_up();
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_foundation::{CFRetained, CFRunLoopTimer, CFString};
    use std::sync::mpsc;

    /// 在测试线程的运行循环中注册独立的模态模式，不依赖应用主线程。
    fn modal_loop() -> (CFRetained<CFRunLoop>, CFRetained<CFString>) {
        let target = CFRunLoop::current().unwrap();
        let mode = CFString::from_str("TabTileTestModalMode");
        target.add_common_mode(Some(&mode));
        // 仅登记名称的空模式会直接退出。添加一次性空定时器，让测试线程实际进入该模式。
        let noop = RcBlock::new(|_: *mut CFRunLoopTimer| {});
        // SAFETY: 使用默认分配器，定时器复制不捕获任何状态的回调。
        let timer =
            unsafe { CFRunLoopTimer::with_handler(None, 0.0, 0.0, 0, 0, Some(&noop)).unwrap() };
        target.add_timer(Some(&timer), Some(&mode));
        (target, mode)
    }

    /// 只运行已登记的非默认模式也应收到任务。
    #[test]
    fn job_runs_in_registered_common_mode() {
        let (target, mode) = modal_loop();
        let (tx, rx) = mpsc::channel();
        post_to(&target, move || {
            let _ = tx.send(std::thread::current().id());
        });
        assert!(rx.try_recv().is_err());
        CFRunLoop::run_in_mode(Some(&mode), 0.0, false);
        assert_eq!(rx.try_recv(), Ok(std::thread::current().id()));
    }

    /// 外层任务还没退出时，新投递的任务应在它启动的嵌套循环中执行。
    #[test]
    fn job_runs_while_earlier_job_is_in_nested_loop() {
        let (target, mode) = modal_loop();
        let (tx, rx) = mpsc::channel();
        post_to(&target, move || {
            let inner = CFRunLoop::current().unwrap();
            let mode = inner.current_mode().unwrap();
            let nested = tx.clone();
            post_to(&inner, move || {
                let _ = nested.send("内层");
            });
            let _ = tx.send("进入");
            CFRunLoop::run_in_mode(Some(&mode), 0.0, false);
            let _ = tx.send("退出");
        });
        CFRunLoop::run_in_mode(Some(&mode), 0.0, false);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), ["进入", "内层", "退出"]);
    }

    /// 同一线程依次投递的任务按顺序执行，再运行一轮也不会重复执行。
    #[test]
    fn jobs_run_in_order() {
        let (target, mode) = modal_loop();
        let (tx, rx) = mpsc::channel();
        for i in 0..3 {
            let tx = tx.clone();
            post_to(&target, move || {
                let _ = tx.send(i);
            });
        }
        CFRunLoop::run_in_mode(Some(&mode), 0.0, false);
        CFRunLoop::run_in_mode(Some(&mode), 0.0, false);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [0, 1, 2]);
    }
}
