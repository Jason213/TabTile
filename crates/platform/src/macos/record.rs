//! 快捷键录制：录制期间用会话级主动 CGEventTap 抓下一次按下的非修饰键并吞掉，
//! 同时临时关闭系统 ⌘Tab 与 ⇧⌘Tab（让这两个组合也能录到），结束时恢复录制前的状态。

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::time::{Duration, Instant};

use objc2_core_foundation::{
    CFMachPort, CFRetained, CFRunLoop, CFRunLoopSource, kCFRunLoopCommonModes,
};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType,
};
use tabtile_core::shortcut::{Key, Mods, Shortcut};

use super::{event_loop, hyper, keymap, session};
use crate::{Event, PlatformError};

/// 进行中的录制。
struct Recording {
    token: u32,
    tap: CFRetained<CFMachPort>,
    source: CFRetained<CFRunLoopSource>,
    /// 录制开始时实际关闭的系统 ⌘Tab 方向。
    cmdtab: [bool; 2],
    /// 仅应用功能键录入使用顶行映射，给它设置独立于设置窗口的时限。
    function_deadline: Option<Instant>,
}

thread_local! {
    static RECORDING: RefCell<Option<Recording>> = const { RefCell::new(None) };
}

/// 是否正在录制快捷键（鼠标拖动在录制期间不触发）。必须在主线程调用。
pub(crate) fn active() -> bool {
    RECORDING.with_borrow(Option::is_some)
}

pub(super) fn capturing_function() -> bool {
    current().is_some_and(|(_, deadline)| deadline.is_some())
}

const FUNCTION_TIMEOUT_MS: u64 = 15_000;

fn capture_expired(
    deadline: Option<Instant>,
    now: Instant,
    allowed: impl FnOnce() -> bool,
) -> bool {
    deadline.is_some_and(|end| now >= end || !allowed())
}

/// 定时检查与事件回调共用截止条件。退出录制后，队列里旧 token 的事件不再投递。
pub(super) fn check_function_capture() {
    if let Some((token, deadline)) = current()
        && capture_expired(deadline, Instant::now(), super::function_keys::can_capture)
    {
        cancel(token);
    }
}

fn current() -> Option<(u32, Option<Instant>)> {
    RECORDING.with_borrow(|r| r.as_ref().map(|r| (r.token, r.function_deadline)))
}

fn cancel(token: u32) {
    if current().is_some_and(|(t, _)| t == token) {
        end();
        event_loop::dispatch(Event::Recorded {
            token,
            shortcut: None,
            hyper: false,
        });
    }
}

/// 开始录制（已在录制时先结束旧的）。没有辅助功能权限、建不了事件拦截时返回错误。
pub(crate) fn begin(token: u32, function: bool) -> Result<(), PlatformError> {
    end();
    let mask = (1u64 << CGEventType::KeyDown.0) | (1 << CGEventType::FlagsChanged.0);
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
    }
    .ok_or(PlatformError::NotTrusted)?;
    let source = CFMachPort::new_run_loop_source(None, Some(&tap), 0).ok_or_else(|| {
        PlatformError::LocalizedOs(tabtile_core::i18n::Localized::render(|lang| {
            tabtile_core::i18n::RECORD_EVENT_FAILED.text(lang).into()
        }))
    })?;
    let main = CFRunLoop::main().ok_or_else(|| {
        PlatformError::LocalizedOs(tabtile_core::i18n::Localized::render(|lang| {
            tabtile_core::i18n::NO_RUN_LOOP.text(lang).into()
        }))
    })?;
    // SAFETY: kCFRunLoopCommonModes 是系统常量。
    main.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
    let cmdtab = session::suspend_cmdtab_for_recording();
    RECORDING.with_borrow_mut(|r| {
        *r = Some(Recording {
            token,
            tap,
            source,
            cmdtab,
            function_deadline: function
                .then(|| Instant::now() + Duration::from_millis(FUNCTION_TIMEOUT_MS)),
        })
    });
    if function {
        if !super::function_keys::prepare_capture() {
            end();
            return Err(PlatformError::Unsupported(tabtile_core::i18n::Label {
                zh: "无法录入功能键，请检查设置窗口是否在前台及键盘映射。",
                en: "Cannot record function keys. Check the settings window is in front and the keyboard mappings are available.",
            }));
        }
        event_loop::refresh_function_keys();
        super::mainq::after(FUNCTION_TIMEOUT_MS, move || cancel(token));
    }
    Ok(())
}

/// 结束录制：拆掉事件拦截并恢复系统 ⌘Tab。没有在录制时什么也不做。
pub(crate) fn end() {
    let Some(r) = RECORDING.with_borrow_mut(Option::take) else {
        return;
    };
    CGEvent::tap_enable(&r.tap, false);
    r.tap.invalidate();
    if let Some(main) = CFRunLoop::main() {
        // SAFETY: 同上。
        main.remove_source(Some(&r.source), unsafe { kCFRunLoopCommonModes });
    }
    session::resume_cmdtab_after_recording(r.cmdtab);
    if r.function_deadline.is_some() {
        event_loop::refresh_function_keys();
    }
}

/// 拦截回调（主线程）：按下的非修饰键结束录制并吞掉；映射不了的键吞掉继续等；修饰键变化放行。
/// Hyper Key（映射后的中转键）放行给 Hyper 拦截记下按住状态；按住它时录到的组合为 ✦（四个修饰键）。
unsafe extern "C-unwind" fn on_tap(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _user: *mut c_void,
) -> *mut CGEvent {
    let pass = event.as_ptr();
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        RECORDING.with_borrow(|r| {
            if let Some(r) = r {
                CGEvent::tap_enable(&r.tap, true);
            }
        });
        return pass;
    }
    if kind != CGEventType::KeyDown {
        return pass;
    }
    let Some((token, deadline)) = current() else {
        return pass;
    };
    if capture_expired(deadline, Instant::now(), super::function_keys::can_capture) {
        super::mainq::run(move || cancel(token));
        return pass;
    }
    // SAFETY: event 在回调期间有效。
    let e = unsafe { event.as_ref() };
    let code = CGEvent::integer_value_field(Some(e), CGEventField::KeyboardEventKeycode) as u32;
    if hyper::is_relay(code) {
        return pass;
    }
    // 长按空格或回车启动录制后，下一次自动重复不能成为录制结果。
    if CGEvent::integer_value_field(Some(e), CGEventField::KeyboardEventAutorepeat) != 0 {
        return std::ptr::null_mut();
    }
    let hyper = hyper::held();
    if hyper {
        hyper::mark_used();
    }
    let mods = if hyper {
        Mods::ALL
    } else {
        session::mods_of(CGEvent::flags(Some(e)))
    };
    // 回调里不拆拦截。投递前再核对时限和焦点，避免切走后回填。
    super::mainq::run(move || {
        if current().is_none_or(|(t, _)| t != token) {
            return;
        }
        if capture_expired(deadline, Instant::now(), super::function_keys::can_capture) {
            cancel(token);
            return;
        }
        if let Some(result) = recorded_event(token, deadline.is_some(), code, mods, hyper) {
            end();
            event_loop::dispatch(result);
        }
    });
    std::ptr::null_mut()
}

fn recorded_event(token: u32, function: bool, code: u32, mods: Mods, hyper: bool) -> Option<Event> {
    if function && let Some(number) = keymap::extended_function_number(code) {
        return Some(Event::ExtendedFunctionRecorded {
            token,
            modifiers: mods,
            number,
        });
    }
    let key = keymap::key_for_carbon(code)?;
    let shortcut =
        (key != Key::Escape || mods != Mods::default()).then_some(Shortcut { mods, key });
    Some(Event::Recorded {
        token,
        shortcut,
        hyper,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capture_rejects_delayed_or_untrusted_events() {
        let now = Instant::now();
        let soon = Some(now + Duration::from_secs(1));
        assert!(capture_expired(Some(now), now, || true));
        assert!(capture_expired(soon, now, || false));
        assert!(!capture_expired(soon, now, || true));
        assert!(!capture_expired(None, now, || panic!("regular shortcut")));
    }

    #[test]
    fn function_capture_extended_row_and_escape() {
        let mods = Mods {
            shift: true,
            ..Mods::default()
        };
        for number in 13..=20 {
            let code = keymap::extended_function_code(number).unwrap();
            assert!(recorded_event(7, false, code, mods, false).is_none());
            assert!(matches!(recorded_event(7,true,code,mods,false),
                Some(Event::ExtendedFunctionRecorded{token:7,number:n,modifiers:m}) if n==number && m==mods));
        }
        assert!(matches!(
            recorded_event(3, true, 0x35, Mods::default(), false),
            Some(Event::Recorded {
                token: 3,
                shortcut: None,
                ..
            })
        ));
    }
}
