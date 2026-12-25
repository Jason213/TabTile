//! macOS 按前台应用启用标准 F 键。IOKit 负责物理键顶行，事件拦截仅负责自定义输出。
//! 在主线程切换策略。只改动本进程新增的键位，并在写入前留下同一次启动内的恢复记录。
mod hid;
mod mapping;

use super::{
    hidmap::Mapping,
    hidprop::{HidClient, HidService},
    keymap, record, session,
};
use mapping::{Owned, TOP_ROW};
use objc2_core_foundation::{
    CFMachPort, CFRetained, CFRunLoop, CFRunLoopSource, kCFRunLoopCommonModes,
};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType,
};
use objc2_foundation::{NSUserDefaults, ns_string};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::NonNull;
use tabtile_core::app_info::APP_ID;
use tabtile_core::function_keys::{Output, ROW, Rule};
use tabtile_core::i18n::{Label, Lang, Localized};
use tabtile_core::shortcut::{Mods, Shortcut};

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn IsSecureEventInputEnabled() -> bool;
}

thread_local! {
    static ENGINE: RefCell<Option<Engine>> = const { RefCell::new(None) };
    static LOCKED: Cell<bool> = const { Cell::new(false) };
    // 切回设置窗口会撤销临时映射，但需要保留上一次应用规则的结果。
    static LAST_NOTICE: RefCell<Option<Localized<String>>> = const { RefCell::new(None) };
    static HOOK_FAILED: Cell<bool> = const { Cell::new(false) };
}

const RECOVERY: Label = Label {
    zh: "无法确认临时映射已撤销。请退出其他改键工具并重启 macOS，再启用 Hyper Key。",
    en: "Could not verify that temporary mappings were removed. Quit other remappers and restart macOS before enabling Hyper Key.",
};
const SERVICE: Label = Label {
    zh: "无法访问键盘服务，请检查键盘连接。",
    en: "Keyboard service unavailable. Check the keyboard connection.",
};
const HOOK: Label = Label {
    zh: "无法拦截按键，自定义输出未启用。请检查辅助功能权限。",
    en: "Custom outputs are unavailable. Check Accessibility permission.",
};

fn report(app: &str, detail: Label) {
    set_notice(Some(Localized::render(|lang| {
        let text = detail.text(lang);
        if app.is_empty() {
            text.to_owned()
        } else {
            format!("{app} · {text}")
        }
    })));
}

fn set_notice(message: Option<Localized<String>>) {
    if LAST_NOTICE.with_borrow(|last| *last == message) {
        return;
    }
    if let Some(m) = &message {
        log::warn!("function keys: {}", m.zh);
    }
    LAST_NOTICE.set(message);
}

/// 主线程读取最近一次功能键应用结果。恢复未完成时优先提示，查询不访问设备。
pub fn function_key_notice(lang: Lang) -> Option<String> {
    if ENGINE.with_borrow(|slot| slot.as_ref().is_some_and(|e| e.pending)) {
        return Some(RECOVERY.text(lang).into());
    }
    let last = LAST_NOTICE.with_borrow(|notice| notice.as_ref().map(|n| n.get(lang).clone()));
    if HOOK_FAILED.get() {
        let hook = HOOK.text(lang);
        return Some(last.map_or_else(|| hook.to_owned(), |m| format!("{hook}\n{m}")));
    }
    last
}

fn no_residual_mappings() -> bool {
    // 读取服务属性时仍需要创建这些服务的 HID 连接。
    let Some(client) = HidClient::new() else {
        return false;
    };
    client.keyboards().is_some_and(|devices| {
        !devices.is_empty()
            && devices
                .iter()
                .all(|k| mapping::clear_of_top_row(k.read().as_deref(), || k.function_map()))
    })
}

fn path() -> PathBuf {
    super::config_dir().join("function-keys.recovery")
}

fn secure() -> bool {
    // SAFETY: 系统只读查询，无入参。
    LOCKED.get() || unsafe { IsSecureEventInputEnabled() } || !super::accessibility_trusted(false)
}

/// 顶行录入只允许在设置所在的应用前台进行，同步检查而不依赖激活通知的顺序。
pub(super) fn can_capture() -> bool {
    !secure() && session::front_rule().0 == APP_ID
}

fn standard_mode() -> bool {
    NSUserDefaults::standardUserDefaults().boolForKey(ns_string!("com.apple.keyboard.fnState"))
}

#[derive(Default)]
struct Presses(HashMap<u32, (Output, bool)>);

impl Presses {
    fn cancel_repeats(&mut self) {
        for (_, repeatable) in self.0.values_mut() {
            *repeatable = false;
        }
    }
    fn down(&mut self, code: u32, output: Output) {
        self.0
            .insert(code, (output, !matches!(output, Output::Extended(..))));
    }
    /// 暂停或切换配置时，保留尚未配对的释放事件，但不接受新的连按。
    fn drain(&mut self, trusted: bool) -> bool {
        self.cancel_repeats();
        if !trusted {
            self.0.clear();
        }
        !self.0.is_empty()
    }
    fn forget_released(&mut self, pressed: impl Fn(u16) -> bool) {
        self.0
            .retain(|&code, (_, repeatable)| *repeatable || pressed(code as u16));
    }
    fn up(&mut self, code: u32) -> Option<Output> {
        self.0.remove(&code).map(|(out, _)| out)
    }
}

struct Engine {
    rules: Vec<Rule>,
    client: HidClient,
    owned: Owned,
    // 同一前台应用下每个设备只尝试一次，记录被跳过的键，拔出后移除。
    seen: HashMap<u64, Option<Vec<u8>>>,
    active: String,
    capturing: bool,
    selected: Vec<u64>,
    held: Presses,
    pending: bool,
    // 撤销时只有认领的设备减少，或上次落盘失败，才需要更新恢复记录。
    journal_dirty: bool,
    failed_app: Option<String>,
    tap: Option<Tap>,
}

impl Engine {
    fn ensure(slot: &mut Option<Self>) -> Option<&mut Self> {
        if slot.is_none() {
            *slot = Self::new(Owned::new());
        }
        slot.as_mut()
    }

    fn new(owned: Owned) -> Option<Self> {
        let Some(client) = HidClient::new() else {
            report("", if owned.is_empty() { SERVICE } else { RECOVERY });
            return None;
        };
        Some(Self {
            rules: Vec::new(),
            client,
            pending: !owned.is_empty(),
            journal_dirty: false,
            failed_app: None,
            owned,
            seen: HashMap::new(),
            active: String::new(),
            capturing: false,
            selected: Vec::new(),
            held: Presses::default(),
            tap: None,
        })
    }

    fn restore(&mut self) -> bool {
        self.reset_input();
        if self.owned.is_empty() && !self.pending {
            return true;
        }
        self.pending = true;
        let before = self.owned.len();
        if before != 0 && !self.restore_devices() {
            return false;
        }
        self.journal_dirty |= self.owned.len() != before;
        if self.journal_dirty {
            if let Err(e) = mapping::save(&path(), &self.owned) {
                log::error!("function keys: 不能更新恢复记录 {e}");
                return false;
            }
            self.journal_dirty = false;
        }
        self.pending = !self.owned.is_empty();
        !self.pending
    }

    fn reset_input(&mut self) {
        self.held.cancel_repeats();
        self.active.clear();
        self.capturing = false;
        self.selected.clear();
        self.seen.clear();
    }

    fn restore_devices(&mut self) -> bool {
        let Some(devices) = self.client.keyboards() else {
            return false;
        };
        for k in devices {
            let Some(ours) = self.owned.get(&k.id) else {
                continue;
            };
            let Some(current) = k.read() else { continue };
            let Some(remaining) = mapping::remove(&current, ours) else {
                continue;
            };
            // 不再持有的条目无需撤销。仍需写回时按本设备的顶行表核对记录。
            if current == remaining
                || (k
                    .function_map()
                    .is_some_and(|table| ours.iter().all(|m| table.contains(m)))
                    && k.replace(&current, &remaining) == Some(true))
            {
                self.owned.remove(&k.id);
            }
        }
        // 断开的服务不再持有映射，新连接会有新的 RegistryID。
        if let Some(live) = self.client.keyboards() {
            self.owned.retain(|id, _| live.iter().any(|k| k.id == *id));
        }
        true
    }

    fn install(&mut self, k: &HidService) -> Result<Option<Vec<u8>>, Label> {
        let Some(available) = k.physical().then(|| k.function_map()).flatten() else {
            return Ok(None);
        };
        if !available.iter().any(|m| self.selected.contains(&m.dst)) {
            return Ok(None);
        }
        let current = k.read().ok_or(Label {
            zh: "无法读取键盘映射，已停止应用规则。",
            en: "Could not read keyboard mappings. Rules were stopped.",
        })?;
        let (additions, conflicts) = mapping::additions(&current, &available, &self.selected);
        if additions.is_empty() {
            return Ok(Some(conflicts));
        }
        let mut wanted = current.clone();
        wanted.extend_from_slice(&additions);
        self.owned.insert(k.id, additions);
        if let Err(e) = mapping::save(&path(), &self.owned) {
            self.owned.remove(&k.id);
            log::error!("function keys: 写入恢复记录失败 {e}");
            return Err(Label {
                zh: "无法保存恢复记录，已停止应用规则。",
                en: "Could not save the recovery file. Rules were stopped.",
            });
        }
        let result = k.replace(&current, &wanted);
        // 写前快照不一致时，record_result 会撤销刚写入恢复文件的认领。
        self.pending = result.is_none();
        self.journal_dirty = self.pending;
        if !mapping::record_result(&mut self.owned, k.id, result) {
            return Err(match result {
                None => Label {
                    zh: "写入前键盘映射已变化，已停止应用规则。",
                    en: "Keyboard mappings changed before the write. Rules were stopped.",
                },
                Some(_) => Label {
                    zh: "键盘映射写入或回读失败，已停止应用规则。",
                    en: "Could not write or verify keyboard mappings. Rules were stopped.",
                },
            });
        }
        Ok(Some(conflicts))
    }

    fn update(&mut self, app: &str, capture: bool) {
        if self.pending && !self.restore() {
            return;
        }
        if self.failed_app.as_deref() == Some(app) {
            return;
        }
        self.failed_app = None;
        let paused = app.is_empty() || secure() || (!capture && record::active());
        let native = paused || standard_mode();
        // 规则变更会先清空 active。定时检查只需重新枚举设备，不必每秒重建相同的键列表。
        if self.active != app || self.capturing != capture || self.selected.is_empty() != native {
            if !self.restore() {
                log::error!("function keys: 未能恢复，停止应用新规则");
                return;
            }
            self.active = app.to_owned();
            self.capturing = capture;
            if !native {
                self.selected = if capture {
                    TOP_ROW.collect()
                } else {
                    selected_keys(&self.rules, app)
                };
            }
            if !paused && !capture {
                LAST_NOTICE.set(None);
            }
        }
        if !self.selected.is_empty()
            && let Err(reason) = self.install_devices()
        {
            report(app, reason);
            self.failed_app = Some(app.to_owned());
            self.restore();
        }
    }

    fn install_devices(&mut self) -> Result<(), Label> {
        let devices = self.client.keyboards().ok_or(SERVICE)?;
        let previous = self.seen.len();
        self.seen
            .retain(|id, _| devices.iter().any(|k| k.id == *id));
        let mut changed = previous != self.seen.len() || previous == 0;
        for k in &devices {
            if self.seen.contains_key(&k.id) {
                continue;
            }
            let conflicts = self.install(k)?;
            self.seen.insert(k.id, conflicts);
            changed = true;
        }
        if changed && !self.capturing {
            let app = &self.active;
            if self.seen.values().all(Option::is_none) {
                report(
                    app,
                    Label {
                        zh: "没有可切换顶行的键盘。请用 Fn 发送标准功能键。",
                        en: "No supported top row found. Use Fn to send standard function keys.",
                    },
                );
            } else {
                update_conflicts(app, self.seen.values().flatten().flatten().copied());
            }
        }
        Ok(())
    }
}

fn update_conflicts(app: &str, keys: impl Iterator<Item = u8>) {
    let mut keys = keys.collect::<Vec<_>>();
    keys.sort_unstable();
    keys.dedup();
    if keys.is_empty() {
        LAST_NOTICE.set(None);
        return;
    }
    let names = keys
        .iter()
        .map(|n| format!("F{n}"))
        .collect::<Vec<_>>()
        .join(", ");
    let message = Localized {
        zh: format!("{app} · {names} 与已有映射冲突，已在受影响的键盘上跳过。"),
        en: format!("{app} · Skipped {names} on keyboards with conflicting mappings."),
    };
    set_notice(Some(message));
}

fn selected_keys(rules: &[Rule], app: &str) -> Vec<u64> {
    ROW.into_iter()
        .zip(TOP_ROW)
        .filter(|(key, _)| {
            rules
                .iter()
                .any(|r| r.from.key == *key && r.app.eq_ignore_ascii_case(app))
        })
        .map(|(_, usage)| usage)
        .collect()
}

/// 拔出键盘时可能没有抬起事件。仅定时清理已停止连按、且 HID 层确认松开的键。
pub(super) fn check_releases() {
    ENGINE.with_borrow_mut(|slot| {
        if let Some(engine) = slot
            && engine.tap.is_some()
            && !engine.held.0.is_empty()
            && engine.rules.iter().all(Rule::standard)
        {
            engine.held.forget_released(|code| {
                CGEventSource::key_state(CGEventSourceStateID::HIDSystemState, code)
            });
        }
    });
}

/// 首条规则录入时也需要设备服务。只复用现有引擎，不创建第二份恢复记录。
pub(super) fn prepare_capture() -> bool {
    if !can_capture() || (ENGINE.with_borrow(Option::is_none) && !release()) {
        return false;
    }
    ENGINE.with_borrow_mut(|slot| {
        let Some(engine) = Engine::ensure(slot) else {
            return false;
        };
        engine.update(APP_ID, true);
        !engine.pending && engine.failed_app.is_none() && engine.active == APP_ID
    })
}

fn active_app<'a>(rules: &[Rule], front: &'a str, capture: bool) -> &'a str {
    let matches = if capture {
        front == APP_ID
    } else {
        rules.iter().any(|r| r.app.eq_ignore_ascii_case(front))
    };
    if matches { front } else { "" }
}

/// 目标应用处于前台，或尚有恢复、释放操作时才保留定时器。
pub(super) fn reevaluate() -> bool {
    ENGINE.with_borrow_mut(|slot| {
        let Some(engine) = slot else { return false };
        let (front, _) = session::front_rule();
        let capture = record::capturing_function();
        let app = active_app(&engine.rules, &front, capture);
        engine.update(app, capture);
        let retiring = engine.tap.is_some() && engine.rules.iter().all(Rule::standard);
        let draining = retiring && engine.held.drain(super::accessibility_trusted(false));
        if retiring && !draining {
            engine.tap = None;
        }
        let active = engine.pending || draining || (!app.is_empty() && !LOCKED.get());
        if !active && !capture && engine.rules.is_empty() {
            *slot = None;
        }
        active
    })
}

pub(super) fn lock(locked: bool) {
    LOCKED.set(locked);
}

pub(super) fn release() -> bool {
    ENGINE.with_borrow_mut(|slot| {
        HOOK_FAILED.set(false);
        LAST_NOTICE.set(None);
        if slot.is_none() {
            match mapping::load(&path(), no_residual_mappings) {
                Ok(owned) if owned.is_empty() => return true,
                Ok(owned) => *slot = Engine::new(owned),
                Err(e) => {
                    log::error!("function keys: 不能读取恢复记录 {e}");
                    report("", RECOVERY);
                    return false;
                }
            }
        }
        let Some(engine) = slot else { return false };
        // 撤权、暂停或更换配置后，即使清理失败也不能继续处理旧规则。
        engine.rules.clear();
        let draining = engine.held.drain(super::accessibility_trusted(false));
        if !draining {
            engine.tap = None;
        }
        engine.failed_app = None;
        if !engine.restore() {
            log::error!("function keys: 未能完全恢复，保留恢复记录");
            return false;
        }
        if !draining {
            *slot = None;
        }
        true
    })
}

// 拦截失败后引擎只保留标准规则，不能把删掉自定义输出后的新配置当成原配置。
fn unchanged(active: &[Rule], requested: &[Rule]) -> bool {
    !HOOK_FAILED.get() && active == requested
}

pub(super) fn configure(rules: &[Rule]) {
    if ENGINE.with_borrow(|s| s.as_ref().is_some_and(|e| unchanged(&e.rules, rules))) {
        return;
    }
    if (!release() && ENGINE.with_borrow(Option::is_none)) || rules.is_empty() {
        return;
    }
    ENGINE.with_borrow_mut(|slot| {
        let Some(engine) = Engine::ensure(slot) else {
            return;
        };
        engine.rules = rules.to_vec();
        if engine.tap.is_none() && rules.iter().any(|r| !r.standard()) {
            engine.tap = Tap::new();
            if engine.tap.is_none() {
                log::warn!("function keys: {}", HOOK.zh);
                HOOK_FAILED.set(true);
                engine.rules.retain(Rule::standard);
            }
        }
    });
}

struct Tap {
    port: CFRetained<CFMachPort>,
    source: CFRetained<CFRunLoopSource>,
}

impl Tap {
    fn new() -> Option<Self> {
        let mask = (1_u64 << CGEventType::KeyDown.0) | (1_u64 << CGEventType::KeyUp.0);
        // SAFETY: 回调是静态函数，没有借用上下文，事件源随本结构销毁。
        let port = unsafe {
            CGEvent::tap_create(
                CGEventTapLocation::SessionEventTap,
                CGEventTapPlacement::HeadInsertEventTap,
                CGEventTapOptions::Default,
                mask,
                Some(on_tap),
                std::ptr::null_mut(),
            )?
        };
        let source = CFMachPort::new_run_loop_source(None, Some(&port), 0)?;
        // SAFETY: kCFRunLoopCommonModes 是系统常量。
        CFRunLoop::main()?.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
        Some(Self { port, source })
    }
}
impl Drop for Tap {
    fn drop(&mut self) {
        CGEvent::tap_enable(&self.port, false);
        self.port.invalidate();
        if let Some(main) = CFRunLoop::main() {
            // SAFETY: 与安装使用同一系统常量。
            main.remove_source(Some(&self.source), unsafe { kCFRunLoopCommonModes });
        }
    }
}

fn destination(output: Output) -> Option<(u32, Mods)> {
    Some(match output {
        Output::Shortcut(sc) => (keymap::carbon_keycode(sc.key)?, sc.mods),
        Output::Extended(mods, n) => (keymap::extended_function_code(n)?, mods),
    })
}

fn flags(mods: Mods, key: u32, old: CGEventFlags) -> CGEventFlags {
    let mut value = old & CGEventFlags::MaskAlphaShift;
    for (on, flag) in [
        (mods.ctrl, CGEventFlags::MaskControl),
        (mods.shift, CGEventFlags::MaskShift),
        (mods.alt, CGEventFlags::MaskAlternate),
        (mods.cmd, CGEventFlags::MaskCommand),
        (keymap::is_function_key(key), CGEventFlags::MaskSecondaryFn),
    ] {
        if on {
            value |= flag;
        }
    }
    value
}

fn lookup(rules: &[Rule], front: &str, input: Shortcut) -> Option<Output> {
    rules
        .iter()
        .find(|rule| rule.from == input && rule.app.eq_ignore_ascii_case(front) && !rule.standard())
        .map(|r| r.to)
}

unsafe extern "C-unwind" fn on_tap(
    _: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _: *mut c_void,
) -> *mut CGEvent {
    let pass = event.as_ptr();
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        ENGINE.with_borrow(|s| {
            if let Some(tap) = s.as_ref().and_then(|e| e.tap.as_ref()) {
                CGEvent::tap_enable(&tap.port, true);
            }
        });
        return pass;
    }
    if !matches!(kind, CGEventType::KeyDown | CGEventType::KeyUp) {
        return pass;
    }
    // SAFETY: 事件只在本次回调中读取和原地修改。不会重新投递而导致循环。
    let e = unsafe { event.as_ref() };
    let code = CGEvent::integer_value_field(Some(e), CGEventField::KeyboardEventKeycode) as u32;
    let Some(key) = keymap::top_row_key(code) else {
        return pass;
    };
    let old = CGEvent::flags(Some(e));
    let repeat = CGEvent::integer_value_field(Some(e), CGEventField::KeyboardEventAutorepeat) != 0;
    ENGINE.with_borrow_mut(|slot| {
        let Some(engine) = slot else { return pass };
        let output = if kind == CGEventType::KeyUp {
            engine.held.up(code)
        } else if repeat {
            match engine.held.0.get(&code).copied() {
                None => None,
                Some((value, true))
                    if !secure()
                        && !record::active()
                        && engine.active == session::front_rule().0 =>
                {
                    Some(value)
                }
                Some(_) => return std::ptr::null_mut(),
            }
        } else {
            engine.held.up(code);
            if engine.active.is_empty() || secure() || record::active() {
                return pass;
            }
            let (front, _) = session::front_rule();
            if engine.active != front {
                return pass;
            }
            let input = Shortcut {
                key,
                mods: session::mods_of(old),
            };
            let target = lookup(&engine.rules, &front, input);
            if let Some(t) = target {
                engine.held.down(code, t);
            }
            target
        };
        let Some(output) = output else { return pass };
        let Some((target, mods)) = destination(output) else {
            return pass;
        };
        CGEvent::set_integer_value_field(
            Some(e),
            CGEventField::KeyboardEventKeycode,
            i64::from(target),
        );
        CGEvent::set_flags(Some(e), flags(mods, target, old));
        pass
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a keyboard with no active top-row remapping"]
    fn damaged_recovery_queries_live_keyboards() -> std::io::Result<()> {
        use std::fs;

        let dir = std::env::temp_dir().join(format!("tabtile-fn-hid-{}", std::process::id()));
        let file = dir.join("function-keys.recovery");
        for bytes in [b"".as_slice(), b"broken\n"] {
            fs::create_dir(&dir)?;
            let result =
                fs::write(&file, bytes).and_then(|()| mapping::load(&file, no_residual_mappings));
            let cleared = !file.try_exists()?;
            if !cleared {
                fs::remove_file(&file)?;
            }
            fs::remove_dir(&dir)?;
            assert!(result?.is_empty());
            assert!(cleared);
        }
        Ok(())
    }

    #[test]
    fn conflict_notice_merges_keyboards_and_clears_on_success() {
        update_conflicts("org.example", [7, 4, 7].into_iter());
        let zh = function_key_notice(Lang::Zh).unwrap();
        assert!(zh.contains("org.example") && zh.contains("F4, F7"));
        assert_eq!(zh.matches("F7").count(), 1);
        assert!(
            function_key_notice(Lang::En)
                .unwrap()
                .contains("Skipped F4, F7")
        );
        HOOK_FAILED.set(true);
        assert!(function_key_notice(Lang::Zh).unwrap().contains(HOOK.zh));
        update_conflicts("org.example", std::iter::empty());
        assert_eq!(function_key_notice(Lang::En).as_deref(), Some(HOOK.en));
        HOOK_FAILED.set(false);
        assert!(function_key_notice(Lang::Zh).is_none());
    }

    #[test]
    fn removing_custom_outputs_after_hook_failure_refreshes_the_policy() {
        let mut rules = vec![
            Rule::new("org.example", "f7", "").unwrap(),
            Rule::new("org.example", "f4", "f16").unwrap(),
        ];
        let standard = [rules[0].clone()];
        rules.retain(Rule::standard);
        HOOK_FAILED.set(true);
        assert!(!unchanged(&rules, &standard));
        HOOK_FAILED.set(false);
        assert!(unchanged(&rules, &standard));
    }

    #[test]
    fn capture_only_overrides_the_settings_app() {
        let rules = [Rule::new("org.example.A", "f7", "").unwrap()];
        assert_eq!(active_app(&[], APP_ID, true), APP_ID);
        assert_eq!(active_app(&rules, APP_ID, false), "");
        assert_eq!(active_app(&rules, "org.example.A", true), "");
        assert_eq!(active_app(&rules, "org.example.A", false), "org.example.A");
    }
    #[test]
    fn standard_and_custom_are_scoped() {
        let rules = [
            Rule::new("org.example.A", "f7", "").unwrap(),
            Rule::new("org.example.A", "f4", "f16").unwrap(),
            Rule::new("org.example.A", "shift+f4", "shift+f16").unwrap(),
            Rule::new("org.example.B", "f4", "cmd+shift+right_bracket").unwrap(),
        ];
        assert_eq!(
            selected_keys(&rules, "org.example.a"),
            [0x70000003d, 0x700000040]
        );
        assert!(selected_keys(&rules, "org.example.A.helper").is_empty());
        let action =
            |app, input: &str| lookup(&rules, app, input.parse().unwrap()).and_then(destination);
        assert_eq!(action("org.example.A", "f7"), None);
        assert_eq!(action("org.example.A", "f4"), Some((0x6a, Mods::default())));
        assert_eq!(
            action("org.example.A", "shift+f4"),
            Some((
                0x6a,
                Mods {
                    shift: true,
                    ..Mods::default()
                }
            ))
        );
        assert_eq!(action("org.example.A", "alt+f4"), None);
        assert_eq!(
            action("org.example.B", "f4"),
            Some((
                0x1e,
                Mods {
                    cmd: true,
                    shift: true,
                    ..Mods::default()
                }
            ))
        );
        assert_eq!(action("org.example.C", "f4"), None);
    }
    #[test]
    fn switching_apps_stops_repeats_but_pairs_the_release() {
        let mut held = Presses::default();
        let out = Output::Shortcut("cmd+x".parse().unwrap());
        held.down(118, out);
        assert_eq!(held.0[&118], (out, true));
        assert!(held.drain(true));
        assert_eq!(held.0[&118], (out, false));
        assert_eq!(held.up(118), Some(out));
        assert_eq!(held.up(118), None);
        held.down(118, Output::Extended(Mods::default(), 16));
        assert!(!held.0[&118].1);
        assert!(!held.drain(false));
        assert_eq!(held.up(118), None);
    }

    #[test]
    fn unplugged_keyboard_does_not_keep_the_tap_alive() {
        let mut keys = Presses::default();
        let out = Output::Extended(Mods::default(), 16);
        keys.down(118, out);
        assert!(keys.drain(true));
        keys.forget_released(|code| code == 118);
        assert!(keys.drain(true));
        keys.forget_released(|_| false);
        assert!(!keys.drain(true));
    }

    #[test]
    fn output_modifiers_replace_input() {
        let old = CGEventFlags::MaskAlphaShift
            | CGEventFlags::MaskSecondaryFn
            | CGEventFlags::MaskCommand;
        let mods = Mods {
            shift: true,
            alt: true,
            ctrl: true,
            ..Mods::default()
        };
        let out = flags(mods, 0x7d, old);
        assert_eq!(session::mods_of(out), mods);
        assert!(!out.contains(CGEventFlags::MaskSecondaryFn));
        assert!(out.contains(CGEventFlags::MaskAlphaShift));
    }
}
