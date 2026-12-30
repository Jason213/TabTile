//! 设置窗口的数据模型：本地配置副本、提交序号与常驻进程回传的状态。
//!
//! 每次修改先作用于本地副本再整份提交，之后的修改继续基于本地副本；只有收到最新请求的确认（或没有未确认的提交时
//! 收到推送）才用常驻进程的配置替换本地副本。由常驻进程决定新配置的请求（录制、预设、导入）确认前不允许其他修改。

use std::path::Path;
use tabtile_core::action::{Action, Category, Command};
use tabtile_core::binding::{
    BindingTarget, binding, binding_owner, set_binding_localized, target_name,
};

use tabtile_core::config::{Config, LoadSource, parse, to_value};
use tabtile_core::custom::{CustomSize, Position, TargetDisplay};
use tabtile_core::drag::{DragKind, drag_warning_label, validate_drag_modifiers};
use tabtile_core::geometry::{Display, Rect};
use tabtile_core::hover_focus::{DELAYS_MS, PauseKey};
use tabtile_core::hyper::{
    ConvertPlan, HyperKey, HyperRelay, HyperStatus, TapAction, apply_convert, plan_convert,
    revert_convert,
};
use tabtile_core::i18n::{self, Label, Lang};
use tabtile_core::layout::{LayoutInput, Outcome, compute};
use tabtile_core::shortcut::{Key, Mods, Shortcut};
use tabtile_core::switcher::{
    AppScope, DesktopScope, Exception, NoIntercept, OnRelease, Order, Placement, ScreenScope, Style,
};
use tabtile_ipc::{ClientMsg, ConflictInfo, PROTOCOL, RecordOutcome, ServerMsg, State};

/// 发往常驻进程的出口（连接与测试替身）。
pub trait Outbox {
    fn send(&self, msg: &ClientMsg);
}

/// 握手结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hello {
    Ok,
    /// 版本不一致时保留对端协议号；首条不是 Hello 时无法确定版本。
    Mismatch(Option<u32>),
}

/// 常驻进程的第一条消息是否为版本一致的 `Hello`。
pub fn on_hello(msg: &ServerMsg) -> Hello {
    match msg {
        ServerMsg::Hello { protocol } if *protocol == PROTOCOL => Hello::Ok,
        ServerMsg::Hello { protocol } => Hello::Mismatch(Some(*protocol)),
        _ => Hello::Mismatch(None),
    }
}

/// 设置窗口的数据。
#[derive(Default)]
pub struct Model {
    /// 首份状态到达前使用启动参数，之后使用常驻进程的实际语言。
    pub lang: Lang,
    /// 本地配置副本（界面显示的就是它）。
    pub cfg: Config,
    /// 常驻进程最近回传的状态；收到第一个之前为 `None`，此时不允许修改。
    pub state: Option<State>,
    /// 最近发出的请求序号。
    pub seq: u64,
    /// 有尚未确认的提交。
    pub unacked: bool,
    /// 有由常驻进程决定新配置的请求（录制、预设、导入）尚未确认。
    pub waiting: bool,
    /// 状态栏要显示的提示（错误、录制结果）；下一次成功修改后清除。
    pub notice: Option<String>,
    /// 正在录制的目标（该录制框显示录制中文案）。
    pub recording: Option<BindingTarget>,
    /// 最近一次录制没有保存的原因及其目标，显示在该录制框下方，直到下一次修改或请求。
    pub record_note: Option<RecordNote>,
}

/// 一次没有保存的录制。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordNote {
    pub target: BindingTarget,
    /// 常驻进程给出的原因。
    pub reason: String,
    /// 因冲突没有保存的组合；其他原因（如缺修饰键）为 `None`。
    pub shortcut: Option<Shortcut>,
}

/// 录制框下方显示的提示：文字，以及录到的组合被占用时可用的处理。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Note {
    pub text: String,
    pub can_swap: bool,
    pub can_take: bool,
}

/// 录到的组合已被别的快捷键占用时的处理。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolve {
    /// 两个快捷键互换。
    Swap,
    /// 用到这里，并清除原来占用它的那个快捷键。
    Take,
}

impl Model {
    /// 在本地副本上修改并整份提交；修改失败时不改、不发送。
    pub fn edit(
        &mut self,
        out: &impl Outbox,
        f: impl FnOnce(&mut Config) -> Result<(), Label>,
    ) -> Result<(), &'static str> {
        if self.state.is_none() {
            return Err(i18n::READING_SETTINGS.text(self.lang));
        }
        if self.waiting {
            return Err(i18n::WAIT_FOR_OPERATION.text(self.lang));
        }
        let mut next = self.cfg.clone();
        f(&mut next).map_err(|e| e.text(self.lang))?;
        self.cfg = next;
        self.seq += 1;
        self.unacked = true;
        self.notice = None;
        self.record_note = None;
        out.send(&ClientMsg::Apply {
            seq: self.seq,
            config: to_value(&self.cfg),
        });
        Ok(())
    }

    /// 发出一个带序号的请求（录制、预设、导入、登录项）。录制、预设、导入在确认前禁止其他修改。
    pub fn request(&mut self, out: &impl Outbox, make: impl FnOnce(u64) -> ClientMsg) {
        self.seq += 1;
        let msg = make(self.seq);
        self.unacked = true;
        self.record_note = None;
        #[cfg(target_os = "macos")]
        if matches!(msg, ClientMsg::RecordFunction { .. }) {
            self.waiting = true;
        }
        self.waiting |= matches!(
            msg,
            ClientMsg::Record { .. } | ClientMsg::Bind { .. } | ClientMsg::Import { .. }
        );
        out.send(&msg);
    }

    /// 收到状态：最新请求的确认、或没有未确认提交时的推送，才替换本地副本；授权、暂停、登录项等每次都更新。
    pub fn on_state(&mut self, ack: Option<u64>, state: State) {
        let latest = ack == Some(self.seq);
        if latest || (ack.is_none() && !self.unacked) {
            self.cfg = parse(&state.config.to_string()).config;
        }
        if latest {
            self.unacked = false;
            self.waiting = false;
        }
        self.lang = state.lang;
        self.state = Some(state);
    }

    /// 开始为 `target` 录制。
    pub fn record(&mut self, out: &impl Outbox, target: BindingTarget) {
        self.request(out, |seq| ClientMsg::Record { seq, target });
        self.recording = Some(target);
    }

    /// 录制结束：冲突或被拒的原因挂到该录制框下方；该框在录制结束后不再显示（显示器页上为录制中拔掉、原本也没有
    /// 绑定的那一块）时，改为显示在状态栏。
    pub fn on_recorded(&mut self, outcome: &RecordOutcome) {
        let Some(target) = self.recording.take() else {
            return;
        };
        let shortcut = match outcome {
            RecordOutcome::Conflict { shortcut, .. } => shortcut.parse().ok(),
            _ => None,
        };
        if let RecordOutcome::Conflict { reason, .. } | RecordOutcome::Rejected { reason, .. } =
            outcome
        {
            let connected = self.state.as_ref().map_or(0, |s| s.displays.len());
            match target {
                BindingTarget::Display(i)
                    if i >= connected.max(self.cfg.display_shortcuts.len()) =>
                {
                    self.notice = Some(reason.clone());
                }
                _ => {
                    self.record_note = Some(RecordNote {
                        target,
                        reason: reason.clone(),
                        shortcut,
                    })
                }
            }
        }
    }

    /// 常驻进程报告的错误，显示在状态栏。
    pub fn on_error(&mut self, message: String) {
        self.notice = Some(message);
    }

    /// `target` 的录制框下方的提示：最近一次录制未保存的原因优先，其次是未生效原因 `conflict`。
    /// 录到的组合被本程序的其他快捷键占用时，写明组合与占用者，并给出处理后两边都能用的处理。
    pub fn note(&self, target: BindingTarget, conflict: String, mac: bool) -> Note {
        let plain = |text: String| Note {
            text,
            ..Note::default()
        };
        let Some(n) = self.record_note.as_ref().filter(|n| n.target == target) else {
            return plain(conflict);
        };
        let taken = n
            .shortcut
            .and_then(|sc| Some((sc, binding_owner(&self.cfg, sc, target)?)));
        let Some((sc, owner)) = taken else {
            return plain(n.reason.clone());
        };
        let hyper = self.cfg.hyper.key.is_some();
        let is_set = |t| {
            matches!(
                t,
                BindingTarget::SwitcherSet(_) | BindingTarget::NewSwitcherSet
            )
        };
        // 组合换到那里能不能用：切换器用不了 Hyper Key 按出的组合；系统自带的切换组合（macOS 的 ⌘Tab，
        // Windows 的 Alt+Tab、Win+Tab）只有切换器能接管，布局快捷键收不到。
        let usable = |at, s: Shortcut| {
            let m = s.mods;
            let system =
                s.key == Key::Tab && !m.ctrl && if mac { m.cmd && !m.alt } else { m.cmd != m.alt };
            if is_set(at) {
                !(hyper && s.is_hyper())
            } else {
                !system
            }
        };
        Note {
            text: self.lang.record_taken(
                &sc.label_as(mac, hyper),
                &target_name(&self.cfg, owner, self.lang),
            ),
            can_swap: usable(target, sc)
                && binding(&self.cfg, target).is_some_and(|old| usable(owner, old)),
            // 切换器每套必须有组合键，不能清除。
            can_take: usable(target, sc) && !is_set(owner),
        }
    }

    /// 可以显示的未生效原因：本地副本与常驻进程的配置一致时才显示，否则下标可能对不上。
    pub fn conflicts(&self) -> &[ConflictInfo] {
        match &self.state {
            Some(s) if !self.unacked => &s.conflicts,
            _ => &[],
        }
    }
}

/// 处理录到的 `sc` 被占用：按 `how` 与占用者互换，或清除占用者，再把 `sc` 设给 `target`。
/// 占用者已不存在时只设 `target`。
pub fn resolve_conflict(
    cfg: &mut Config,
    target: BindingTarget,
    sc: Shortcut,
    how: Resolve,
) -> Result<(), Label> {
    if let Some(owner) = binding_owner(cfg, sc, target) {
        let left = match how {
            Resolve::Swap => binding(cfg, target),
            Resolve::Take => None,
        };
        set_binding_localized(cfg, owner, left)?;
    }
    set_binding_localized(cfg, target, Some(sc)).map(|_| ())
}

/// 只在提交时生效的输入框（间隙、显示延迟）的回写：配置里的值变了才回写，
/// 避免收到其他修改的回执或状态推送时覆盖正在输入、尚未提交的文字。
#[derive(Default)]
pub struct FieldText {
    shown: Option<String>,
}

impl FieldText {
    /// 配置里的当前值；与上次写入输入框的相同时返回 `None`（不回写）。
    pub fn update(&mut self, value: String) -> Option<String> {
        if self.shown.as_deref() == Some(value.as_str()) {
            return None;
        }
        self.shown = Some(value.clone());
        Some(value)
    }

    /// 下一次 `update` 一定回写（输入被拒、或需要把输入规范成配置里的写法时）。
    pub fn reset(&mut self) {
        self.shown = None;
    }
}

/// 窗口间隙：不小于 0 的数字。
pub fn set_gap(cfg: &mut Config, text: &str) -> Result<(), Label> {
    match text.trim().parse::<f64>() {
        Ok(v) if v >= 0.0 && v.is_finite() => {
            cfg.layout.gap = v;
            Ok(())
        }
        _ => Err(i18n::INVALID_GAP),
    }
}

/// 鼠标拖动窗口的总开关（供 `App::edit` 使用，不会失败）。
pub fn set_drag_enabled(c: &mut Config, on: bool) -> Result<(), Label> {
    c.mouse_drag.enabled = on;
    Ok(())
}

/// 切换某一组的一个修饰键：`index` 0 到 3 依次为 ctrl、alt、shift、cmd（Windows 上为 Win）。
///
/// # Errors
/// 改完为空或两组相同时返回给用户看的说明，且不改动 `c`。
pub fn toggle_drag_mod(c: &mut Config, kind: DragKind, index: usize) -> Result<(), Label> {
    let mut s = c.mouse_drag;
    let m = match kind {
        DragKind::Move => &mut s.move_mods,
        DragKind::Resize => &mut s.resize_mods,
    };
    let flag = match index {
        0 => &mut m.ctrl,
        1 => &mut m.alt,
        2 => &mut m.shift,
        _ => &mut m.cmd,
    };
    *flag = !*flag;
    validate_drag_modifiers(&s)?;
    c.mouse_drag = s;
    Ok(())
}

/// 悬停聚焦的开关项：`which` 依次为 0 总开关、1 停下才切换、2 仅两块及以上显示器、3 仅移到另一块显示器、
/// 4 切换桌面后不自动聚焦。
///
/// # Errors
/// `which` 超出范围时返回 `NO_TARGET`，不改动 `c`。
pub fn set_hover_toggle(c: &mut Config, which: usize, on: bool) -> Result<(), Label> {
    let h = &mut c.hover_focus;
    let slot = match which {
        0 => &mut h.enabled,
        1 => &mut h.require_stop,
        2 => &mut h.require_multiple_displays,
        3 => &mut h.require_display_change,
        4 => &mut h.ignore_space_change,
        _ => return Err(i18n::NO_TARGET),
    };
    *slot = on;
    Ok(())
}

/// 按下拉序号设置悬停聚焦的等待时间（`DELAYS_MS` 的下标）。
///
/// # Errors
/// 序号超出范围时返回 `NO_TARGET`，不改动 `c`。
pub fn set_hover_delay(c: &mut Config, index: usize) -> Result<(), Label> {
    c.hover_focus.delay_ms = *DELAYS_MS.get(index).ok_or(i18n::NO_TARGET)?;
    Ok(())
}

/// 按下拉序号设置悬停聚焦的暂停键：0 Ctrl、1 Alt（macOS 为 Option）、2 不使用。
///
/// # Errors
/// 序号超出范围时返回 `NO_TARGET`，不改动 `c`。
pub fn set_hover_pause_key(c: &mut Config, index: usize) -> Result<(), Label> {
    c.hover_focus.pause_key = *PAUSE_KEYS.get(index).ok_or(i18n::NO_TARGET)?;
    Ok(())
}

/// 暂停键下拉的顺序。
const PAUSE_KEYS: [PauseKey; 3] = [PauseKey::Ctrl, PauseKey::Alt, PauseKey::Off];

/// 等待时间在下拉中的序号；配置读入时已保证取值合法，不在表中时按第一项。
pub fn hover_delay_index(ms: u32) -> usize {
    DELAYS_MS.iter().position(|&d| d == ms).unwrap_or(0)
}

/// 暂停键在下拉中的序号。
pub fn hover_key_index(k: PauseKey) -> usize {
    PAUSE_KEYS.iter().position(|&p| p == k).unwrap_or(0)
}

/// 某一组修饰键值得提醒时的文字（只用 Shift、Windows 上只用 Win）；没有时为空串。
pub fn drag_hint(m: Mods, windows: bool, lang: Lang) -> &'static str {
    drag_warning_label(m, windows).map_or("", |label| label.text(lang))
}

/// 数字的显示：整数不带小数点。
pub fn format_number(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{v:.0}")
    } else {
        v.to_string()
    }
}

/// 快捷键列表中的一行（布局动作或自定义尺寸）。
#[derive(Clone, Debug, PartialEq)]
pub struct BindingRow {
    pub category: String,
    pub label: String,
    /// 当前组合的显示文字；未绑定为“未设置”。
    pub key: String,
    /// 当前组合逐个键帽的文字；未绑定为空。
    pub keys: Vec<String>,
    /// 该目标未生效的原因；生效时为空。
    pub conflict: String,
    pub target: BindingTarget,
}

/// 一行的组合文字、键帽与冲突原因；Hyper Key 开启时四修饰键组合显示为 ✦。
fn row(
    cfg: &Config,
    conflicts: &[ConflictInfo],
    mac: bool,
    lang: Lang,
    target: BindingTarget,
) -> (String, Vec<String>, String) {
    let sc = binding(cfg, target);
    let hyper = cfg.hyper.key.is_some();
    let key = sc.map_or_else(
        || i18n::UNASSIGNED.text(lang).to_owned(),
        |sc| sc.label_as(mac, hyper),
    );
    let keys = sc.map(|sc| sc.keycaps_as(mac, hyper)).unwrap_or_default();
    let conflict = conflicts
        .iter()
        .find(|c| c.target == target)
        .map(|c| c.reason.clone())
        .unwrap_or_default();
    (key, keys, conflict)
}

/// 布局快捷键页的 38 个动作，按 `Action::ALL` 的顺序；不含“显示器”类（移到下一块、上一块在显示器页，见 `adjacent_rows`）。
pub fn binding_rows(
    cfg: &Config,
    conflicts: &[ConflictInfo],
    mac: bool,
    lang: Lang,
) -> Vec<BindingRow> {
    action_rows(cfg, conflicts, mac, lang, |c| c != Category::Displays)
}

/// 显示器页顶部的“移到下一块显示器”“移到上一块显示器”两行（目标仍是布局动作）。
pub fn adjacent_rows(
    cfg: &Config,
    conflicts: &[ConflictInfo],
    mac: bool,
    lang: Lang,
) -> Vec<BindingRow> {
    action_rows(cfg, conflicts, mac, lang, |c| c == Category::Displays)
}

/// 类别满足 `keep` 的布局动作各一行，按 `Action::ALL` 的顺序。
fn action_rows(
    cfg: &Config,
    conflicts: &[ConflictInfo],
    mac: bool,
    lang: Lang,
    keep: impl Fn(Category) -> bool,
) -> Vec<BindingRow> {
    Action::ALL
        .iter()
        .filter(|a| keep(a.category()))
        .map(|a| {
            let target = BindingTarget::Action(*a);
            let (key, keys, conflict) = row(cfg, conflicts, mac, lang, target);
            BindingRow {
                category: a.category().label(lang).to_owned(),
                label: a.label(lang).to_owned(),
                key,
                keys,
                conflict,
                target,
            }
        })
        .collect()
}

/// 按名称或类别过滤（不区分大小写）；去掉首尾空白后为空时返回全部。
pub fn filter_rows(rows: &[BindingRow], query: &str) -> Vec<BindingRow> {
    let q = query.trim().to_lowercase();
    rows.iter()
        .filter(|r| {
            q.is_empty()
                || r.label.to_lowercase().contains(&q)
                || r.category.to_lowercase().contains(&q)
        })
        .cloned()
        .collect()
}

/// 全部自定义尺寸，`label` 为名称。
pub fn custom_rows(
    cfg: &Config,
    conflicts: &[ConflictInfo],
    mac: bool,
    lang: Lang,
) -> Vec<BindingRow> {
    cfg.custom_sizes
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let target = BindingTarget::Custom(i);
            let (key, keys, conflict) = row(cfg, conflicts, mac, lang, target);
            BindingRow {
                category: String::new(),
                label: c.name.clone(),
                key,
                keys,
                conflict,
                target,
            }
        })
        .collect()
}

/// Hyper Key 下拉的选项：首项 `None` 为关闭，其余为本平台可选的键。
pub fn hyper_choices(windows: bool) -> Vec<Option<HyperKey>> {
    std::iter::once(None)
        .chain(HyperKey::choices(windows).iter().copied().map(Some))
        .collect()
}

/// 下拉选项的显示名：macOS 用符号，Windows 写作 Ctrl / Alt / Shift / Win。
pub fn hyper_choice_label(key: Option<HyperKey>, windows: bool) -> Label {
    match key {
        None => i18n::HYPER_OFF,
        Some(HyperKey::CapsLock) => i18n::HYPER_CAPS,
        Some(HyperKey::RightCmd) => i18n::HYPER_RCMD,
        Some(HyperKey::RightAlt) => i18n::HYPER_RALT,
        Some(HyperKey::RightCtrl) if windows => i18n::HYPER_RCTRL_WIN,
        Some(HyperKey::RightCtrl) => i18n::HYPER_RCTRL_MAC,
        Some(HyperKey::RightShift) if windows => i18n::HYPER_RSHIFT_WIN,
        Some(HyperKey::RightShift) => i18n::HYPER_RSHIFT_MAC,
        Some(HyperKey::LeftCmd) if windows => i18n::HYPER_LWIN,
        Some(HyperKey::LeftCmd) => i18n::HYPER_LCMD,
        Some(HyperKey::LeftAlt) if windows => i18n::HYPER_LALT_WIN,
        Some(HyperKey::LeftAlt) => i18n::HYPER_LALT_MAC,
        Some(HyperKey::LeftCtrl) if windows => i18n::HYPER_LCTRL_WIN,
        Some(HyperKey::LeftCtrl) => i18n::HYPER_LCTRL_MAC,
        Some(HyperKey::LeftShift) if windows => i18n::HYPER_LSHIFT_WIN,
        Some(HyperKey::LeftShift) => i18n::HYPER_LSHIFT_MAC,
    }
}

/// Hyper Key 下拉下方的说明：选了键时写明它发送的组合与 ✦ 显示，选修饰键时再提醒它不能当普通修饰键用；关闭时说明用途。
pub fn hyper_desc(key: Option<HyperKey>, windows: bool, lang: Lang) -> String {
    let mods = if windows {
        "Ctrl+Alt+Shift+Win"
    } else {
        "⌃⌥⇧⌘"
    };
    let label = hyper_choice_label(key, windows).text(lang);
    match key {
        Some(HyperKey::CapsLock) => lang.hyper_desc(label, mods),
        Some(HyperKey::LeftCmd) if windows => lang.hyper_win_key_desc(label, mods),
        Some(HyperKey::LeftAlt) if windows => lang.hyper_left_alt_desc(label, mods),
        Some(_) => lang.hyper_modifier_desc(label, mods),
        None => lang.hyper_off_desc(mods),
    }
}

/// 在下拉里改选 Hyper Key 后要做的事。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HyperChange {
    /// 直接写入：换键、没有可转换的快捷键，或关闭时没有转换记录。
    Set(Option<HyperKey>),
    /// 从关闭改成 `key`：先问是否按 `plan` 把布局快捷键换成 ✦。
    AskConvert { key: HyperKey, plan: ConvertPlan },
    /// 从开启改成关闭且有转换记录：先问是否换回。
    AskRevert,
}

/// 判断改选为 `key` 时直接写入还是先弹确认框。
pub fn hyper_change(cfg: &Config, key: Option<HyperKey>) -> HyperChange {
    match (cfg.hyper.key, key) {
        (None, Some(k)) => {
            let plan = plan_convert(cfg);
            if plan.changes.is_empty() {
                HyperChange::Set(key)
            } else {
                HyperChange::AskConvert { key: k, plan }
            }
        }
        (Some(_), None) if !cfg.hyper.converted.is_empty() => HyperChange::AskRevert,
        _ => HyperChange::Set(key),
    }
}

/// 开启或换成 `key`；`plan` 为要一并应用的一键转换，与设键在同一次修改里提交。
pub fn enable_hyper(
    cfg: &mut Config,
    key: HyperKey,
    plan: Option<&ConvertPlan>,
) -> Result<(), Label> {
    cfg.hyper.key = Some(key);
    if let Some(plan) = plan {
        apply_convert(cfg, plan);
    }
    Ok(())
}

/// 关闭 Hyper Key：`restore` 时按转换记录换回原快捷键，否则保留 ✦ 快捷键、只清空记录。
pub fn disable_hyper(cfg: &mut Config, restore: bool) -> Result<(), Label> {
    if restore {
        revert_convert(cfg);
    } else {
        cfg.hyper.converted.clear();
    }
    cfg.hyper.key = None;
    Ok(())
}

/// 设置单独按下 Hyper Key（大写锁定）时的动作。
pub fn set_hyper_tap(cfg: &mut Config, tap: TapAction) -> Result<(), Label> {
    cfg.hyper.tap = tap;
    Ok(())
}

/// 设置 macOS 的中转键（常驻进程收到新配置后撤掉旧映射、写入新映射）。
pub fn set_hyper_relay(cfg: &mut Config, relay: HyperRelay) -> Result<(), Label> {
    cfg.hyper.relay = relay;
    Ok(())
}

/// 状态标记的文字与是否正常：正常为“已启用”（成功色），否则为“未生效”（警示色），原因见
/// `hyper_status_reason`。原因不放进标记：标记不换行，较长的原因在英文界面和窄窗口下会撑出卡片。
pub fn hyper_status_text(status: HyperStatus, lang: Lang) -> (String, bool) {
    let ok = status == HyperStatus::Active;
    let label = if ok {
        i18n::HYPER_ACTIVE
    } else {
        i18n::HYPER_INACTIVE
    };
    (label.text(lang).to_owned(), ok)
}

/// 未生效的原因，显示在状态行下方；已启用时为空，关闭（只在刚开启、主程序尚未回传新状态时出现）也为空。
pub fn hyper_status_reason(status: HyperStatus, lang: Lang) -> &'static str {
    match status {
        HyperStatus::Active | HyperStatus::Off => "",
        HyperStatus::NoAccessibility => i18n::HYPER_NO_AX.text(lang),
        HyperStatus::Paused => i18n::HYPER_PAUSED.text(lang),
        HyperStatus::MappingLost => i18n::HYPER_MAPPING_LOST.text(lang),
        HyperStatus::HookUnavailable => i18n::HYPER_HOOK_DOWN.text(lang),
    }
}

/// 开启时转换确认框的正文：先问转换数；有保留项时另起一行写保留数，以及各项名称与当前组合
/// （`mac` 决定组合的写法）。
pub fn convert_prompt(plan: &ConvertPlan, cfg: &Config, mac: bool, lang: Lang) -> String {
    let ask = lang.hyper_convert_prompt(plan.changes.len());
    if plan.kept.is_empty() {
        return ask;
    }
    let kept = plan
        .kept
        .iter()
        .map(|&t| {
            let name = target_name(cfg, t, lang);
            binding(cfg, t).map_or_else(
                || name.clone(),
                |sc| lang.hyper_kept_item(&name, &sc.label(mac)),
            )
        })
        .collect::<Vec<_>>()
        .join(i18n::LIST_JOIN.text(lang));
    format!("{ask}\n{}", lang.hyper_convert_kept(plan.kept.len(), &kept))
}

/// 转换后放进状态栏的提示：列出因撞车保留原样的快捷键名称；没有保留项时为 `None`。
pub fn kept_notice(plan: &ConvertPlan, cfg: &Config, lang: Lang) -> Option<String> {
    if plan.kept.is_empty() {
        return None;
    }
    let names = plan
        .kept
        .iter()
        .map(|&t| target_name(cfg, t, lang))
        .collect::<Vec<_>>()
        .join(i18n::LIST_JOIN.text(lang));
    Some(lang.hyper_kept_notice(&names))
}

/// 显示器示意图里的一块：按全部显示器的包围盒平移到原点后、除以包围盒最长边归一化的位置与大小（0–1），
/// 编号（1 起）与是否主屏。
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayBoxData {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub number: usize,
    pub primary: bool,
}

/// 示意图的方框：按常驻程序给的顺序编号（编号即下标 + 1，与按键时的编号同一来源），这里不重新排序。
/// 没有显示器时为空。
pub fn display_boxes(displays: &[tabtile_ipc::DisplayInfo]) -> Vec<DisplayBoxData> {
    let left = displays.iter().map(|d| d.frame.x).min().unwrap_or(0);
    let top = displays.iter().map(|d| d.frame.y).min().unwrap_or(0);
    let right = displays.iter().map(|d| d.frame.right()).max().unwrap_or(0);
    let bottom = displays.iter().map(|d| d.frame.bottom()).max().unwrap_or(0);
    let side = (right - left).max(bottom - top).max(1) as f32;
    displays
        .iter()
        .enumerate()
        .map(|(i, d)| DisplayBoxData {
            x: (d.frame.x - left) as f32 / side,
            y: (d.frame.y - top) as f32 / side,
            w: d.frame.w as f32 / side,
            h: d.frame.h as f32 / side,
            number: i + 1,
            primary: d.primary,
        })
        .collect()
}

/// 显示器页的一行：组合文字、键帽、冲突原因与目标，以及这块显示器当前是否连接。
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayRowData {
    pub row: BindingRow,
    pub connected: bool,
}

/// “移到第 N 块显示器”的各行：行数取已连接块数、已配置的最大序号与正在录制的目标序号中的最大者；序号不小于
/// 已连接块数的行标为未连接，快捷键照常显示（保留，按下时不动作）。录制中拔掉目标屏时，该行保留到录制结束，
/// 录制提示不会随行数减少而消失。
pub fn display_rows(
    cfg: &Config,
    conflicts: &[ConflictInfo],
    connected: usize,
    recording: Option<BindingTarget>,
    mac: bool,
    lang: Lang,
) -> Vec<DisplayRowData> {
    let recording = match recording {
        Some(BindingTarget::Display(i)) => i + 1,
        _ => 0,
    };
    (0..connected.max(cfg.display_shortcuts.len()).max(recording))
        .map(|i| {
            let target = BindingTarget::Display(i);
            let (key, keys, conflict) = row(cfg, conflicts, mac, lang, target);
            DisplayRowData {
                row: BindingRow {
                    category: String::new(),
                    label: lang.display_name(i + 1),
                    key,
                    keys,
                    conflict,
                    target,
                },
                connected: i < connected,
            }
        })
        .collect()
}

/// 自定义尺寸编辑框的内容。`position` 依次为 居中、上、下、左、右、左上、右上、左下、右下、自定义原点；
/// `display` 依次为 不变、下一块、上一块、指定显示器；`index` 为显示器序号，从 1 起。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CustomForm {
    pub name: String,
    pub width: String,
    pub height: String,
    pub position: usize,
    pub x: String,
    pub y: String,
    pub display: usize,
    pub index: String,
}

/// 编辑框里可选的固定位置（不含最后一项“自定义原点”）。
const POSITIONS: [Position; 9] = [
    Position::Center,
    Position::Top,
    Position::Bottom,
    Position::Left,
    Position::Right,
    Position::TopLeft,
    Position::TopRight,
    Position::BottomLeft,
    Position::BottomRight,
];

/// 把编辑框内容转成自定义尺寸；`keep` 为保留的快捷键（编辑时为原值，新增时为 `None`）。
///
/// # Errors
/// 名称为空、宽高不是大于零的数字（留空除外）、原点不是数字、显示器序号不是正整数时返回界面文案。
pub fn validate_custom(form: &CustomForm, keep: Option<Shortcut>) -> Result<CustomSize, Label> {
    let name = form.name.trim();
    if name.is_empty() {
        return Err(i18n::NAME_REQUIRED);
    }
    let size = |t: &str| -> Result<Option<f64>, Label> {
        let t = t.trim();
        if t.is_empty() {
            return Ok(None);
        }
        match t.parse::<f64>() {
            Ok(v) if v > 0.0 && v.is_finite() => Ok(Some(v)),
            _ => Err(i18n::INVALID_DIMENSIONS),
        }
    };
    let width = size(&form.width)?;
    let height = size(&form.height)?;
    let position = match POSITIONS.get(form.position) {
        Some(p) => *p,
        None => {
            let num = |t: &str| t.trim().parse::<f64>().ok().filter(|v| v.is_finite());
            match (num(&form.x), num(&form.y)) {
                (Some(x), Some(y)) => Position::Origin { x, y },
                _ => return Err(i18n::INVALID_ORIGIN),
            }
        }
    };
    let display = match form.display {
        0 => TargetDisplay::Same,
        1 => TargetDisplay::Next,
        2 => TargetDisplay::Previous,
        _ => match form.index.trim().parse::<usize>() {
            Ok(n) if n >= 1 => TargetDisplay::Index(n - 1),
            _ => return Err(i18n::INVALID_DISPLAY_NUMBER),
        },
    };
    Ok(CustomSize {
        name: name.to_owned(),
        shortcut: keep,
        position,
        width,
        height,
        display,
    })
}

/// 编辑框里的宽或高。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Width,
    Height,
}

/// 宽或高输入框下方的即时解释：比例给出百分数，长度给出单位（macOS 为 pt，Windows 为 DIP），留空为保持当前值。
/// 返回解释文字与是否为错误（与 `validate_custom` 的宽高规则一致）。
pub fn size_hint(text: &str, axis: Axis, mac: bool, lang: Lang) -> (String, bool) {
    let (dim, keep) = match axis {
        Axis::Width => (i18n::WIDTH, i18n::KEEP_CURRENT_WIDTH),
        Axis::Height => (i18n::HEIGHT, i18n::KEEP_CURRENT_HEIGHT),
    };
    let t = text.trim();
    if t.is_empty() {
        return (keep.text(lang).to_owned(), false);
    }
    match t.parse::<f64>() {
        Ok(v) if v > 0.0 && v.is_finite() && v <= 1.0 => (
            lang.size_percent(dim.text(lang), (v * 100.0).round()),
            false,
        ),
        Ok(v) if v > 1.0 && v.is_finite() => (
            format!("= {} {}", format_number(v), if mac { "pt" } else { "DIP" }),
            false,
        ),
        _ => (i18n::POSITIVE_NUMBER.text(lang).to_owned(), true),
    }
}

/// 原点（选“自定义原点”时）或显示器序号（选“指定显示器”时）不合法的即时提示；合法或未选这两项时为空。
/// 宽高的错误由 `size_hint` 单独显示，名称为空不算错误。
pub fn layout_hint(form: &CustomForm, lang: Lang) -> &'static str {
    let named = CustomForm {
        name: "预览".into(),
        ..form.clone()
    };
    match validate_custom(&named, None) {
        Err(e) if e == i18n::INVALID_ORIGIN || e == i18n::INVALID_DISPLAY_NUMBER => e.text(lang),
        _ => "",
    }
}

/// 示意预览里的窗口框：相对示意屏幕的位置与大小（0–1），以及宽、高是否为“保持当前”。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreviewBox {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub keep_w: bool,
    pub keep_h: bool,
}

/// 按编辑框内容计算示意预览：用核心布局规则把该尺寸放到一块整屏为 `screen`（逻辑单位）的示意显示器上，
/// “当前窗口”取屏幕宽高各一半、居中的假想窗口（供留空的一边使用）。表单不合法时为 `None`；预览不要求名称。
pub fn preview(form: &CustomForm, screen: (f64, f64)) -> Option<PreviewBox> {
    let named = CustomForm {
        name: "预览".into(),
        ..form.clone()
    };
    let size = validate_custom(&named, None).ok()?;
    let (keep_w, keep_h) = (size.width.is_none(), size.height.is_none());
    let (sw, sh) = (screen.0.round() as i32, screen.1.round() as i32);
    let full = Rect {
        x: 0,
        y: 0,
        w: sw,
        h: sh,
    };
    let display = Display {
        id: 0,
        frame: full,
        work: full,
        scale: 1.0,
    };
    let window = Rect {
        x: sw / 4,
        y: sh / 4,
        w: sw / 2,
        h: sh / 2,
    };
    // 自定义尺寸的落位不使用间隙，布局设置取默认值即可。
    let settings = Config::default().layout;
    let custom = [size];
    let input = LayoutInput {
        command: Command::Custom(0),
        step: 0,
        window,
        displays: std::slice::from_ref(&display),
        current: 0,
        settings: &settings,
        custom: &custom,
    };
    let Outcome::Move { rect, .. } = compute(&input) else {
        return None;
    };
    let (fw, fh) = (f64::from(sw), f64::from(sh));
    Some(PreviewBox {
        x: f64::from(rect.x) / fw,
        y: f64::from(rect.y) / fh,
        w: f64::from(rect.w) / fw,
        h: f64::from(rect.h) / fh,
        keep_w,
        keep_h,
    })
}

/// 编辑已有自定义尺寸时编辑框的初始内容。
pub fn custom_form(c: &CustomSize) -> CustomForm {
    let text = |v: Option<f64>| v.map(format_number).unwrap_or_default();
    let (position, x, y) = match c.position {
        Position::Origin { x, y } => (POSITIONS.len(), format_number(x), format_number(y)),
        p => (
            POSITIONS.iter().position(|q| *q == p).unwrap_or(0),
            "0".to_owned(),
            "0".to_owned(),
        ),
    };
    let (display, index) = match c.display {
        TargetDisplay::Same => (0, 1),
        TargetDisplay::Next => (1, 1),
        TargetDisplay::Previous => (2, 1),
        TargetDisplay::Index(i) => (3, i + 1),
    };
    CustomForm {
        name: c.name.clone(),
        width: text(c.width),
        height: text(c.height),
        position,
        x,
        y,
        display,
        index: index.to_string(),
    }
}

/// 删除第 `i` 个自定义尺寸（其后各项前移，快捷键随项目一起移动）。
///
/// # Errors
/// 下标不存在时返回“目标不存在”。
pub fn delete_custom(cfg: &mut Config, i: usize) -> Result<(), Label> {
    if i >= cfg.custom_sizes.len() {
        return Err(i18n::NO_TARGET);
    }
    cfg.custom_sizes.remove(i);
    Ok(())
}

/// 切换器每套里用下拉框选择的项。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetField {
    Apps,
    Screens,
    Desktops,
    Minimized,
    Hidden,
    Fullscreen,
    Windowless,
    Order,
    Style,
    OnRelease,
}

/// 各项的选项文字，顺序与对应枚举的声明顺序一致（`field_index` 依赖这一点）。
pub fn options(field: SetField) -> &'static [Label] {
    match field {
        SetField::Apps => &[
            i18n::SCOPE_ALL,
            i18n::SCOPE_CURRENT_APP,
            i18n::SCOPE_OTHER_APPS,
        ],
        SetField::Screens => &[i18n::SCOPE_ALL, i18n::SCOPE_SWITCHER_DISPLAY],
        SetField::Desktops => &[i18n::SCOPE_ALL, i18n::SCOPE_CURRENT_DESKTOP],
        SetField::Minimized | SetField::Hidden | SetField::Fullscreen | SetField::Windowless => {
            &[i18n::PLACE_SHOW, i18n::PLACE_END, i18n::PLACE_HIDE]
        }
        SetField::Order => &[i18n::ORDER_RECENT, i18n::ORDER_CREATED, i18n::ORDER_NAME],
        SetField::Style => &[i18n::STYLE_ICONS, i18n::STYLE_THUMBNAILS, i18n::STYLE_LIST],
        SetField::OnRelease => &[i18n::RELEASE_SWITCH, i18n::RELEASE_KEEP],
    }
}

/// 把第 `set` 套的 `field` 设为第 `index` 个选项。
///
/// # Errors
/// 套或选项不存在时返回原因。
pub fn set_field(cfg: &mut Config, set: usize, field: SetField, index: usize) -> Result<(), Label> {
    if index >= options(field).len() {
        return Err(i18n::NO_OPTION);
    }
    let s = cfg.switcher.sets.get_mut(set).ok_or(i18n::NO_TARGET)?;
    const PLACE: [Placement; 3] = [Placement::Show, Placement::End, Placement::Hide];
    match field {
        SetField::Apps => s.apps = [AppScope::All, AppScope::Current, AppScope::Others][index],
        SetField::Screens => s.screens = [ScreenScope::All, ScreenScope::SwitcherScreen][index],
        SetField::Desktops => s.desktops = [DesktopScope::All, DesktopScope::Current][index],
        SetField::Minimized => s.minimized = PLACE[index],
        SetField::Hidden => s.hidden = PLACE[index],
        SetField::Fullscreen => s.fullscreen = PLACE[index],
        SetField::Windowless => s.windowless = PLACE[index],
        SetField::Order => s.order = [Order::Recent, Order::Created, Order::Name][index],
        SetField::Style => s.style = [Style::Icons, Style::Thumbnails, Style::List][index],
        SetField::OnRelease => s.on_release = [OnRelease::Switch, OnRelease::KeepOpen][index],
    }
    Ok(())
}

/// 第 `set` 套 `field` 当前选项的下标；套不存在时为 0。
pub fn field_index(cfg: &Config, set: usize, field: SetField) -> usize {
    let Some(s) = cfg.switcher.sets.get(set) else {
        return 0;
    };
    match field {
        SetField::Apps => s.apps as usize,
        SetField::Screens => s.screens as usize,
        SetField::Desktops => s.desktops as usize,
        SetField::Minimized => s.minimized as usize,
        SetField::Hidden => s.hidden as usize,
        SetField::Fullscreen => s.fullscreen as usize,
        SetField::Windowless => s.windowless as usize,
        SetField::Order => s.order as usize,
        SetField::Style => s.style as usize,
        SetField::OnRelease => s.on_release as usize,
    }
}

/// 第 `set` 套的“显示按键提示”。
///
/// # Errors
/// 套不存在时返回“目标不存在”。
pub fn set_show_hints(cfg: &mut Config, set: usize, on: bool) -> Result<(), Label> {
    cfg.switcher
        .sets
        .get_mut(set)
        .ok_or(i18n::NO_TARGET)?
        .show_hints = on;
    Ok(())
}

/// 第 `set` 套的“同一应用的窗口合并为一项”。
///
/// # Errors
/// 套不存在时返回“目标不存在”。
pub fn set_group_by_app(cfg: &mut Config, set: usize, on: bool) -> Result<(), Label> {
    cfg.switcher
        .sets
        .get_mut(set)
        .ok_or(i18n::NO_TARGET)?
        .group_by_app = on;
    Ok(())
}

/// 第 `set` 套的“显示浏览器标签页”（只在应用范围为当前应用时生效）。
///
/// # Errors
/// 套不存在时返回“目标不存在”。
pub fn set_browser_tabs(cfg: &mut Config, set: usize, on: bool) -> Result<(), Label> {
    cfg.switcher
        .sets
        .get_mut(set)
        .ok_or(i18n::NO_TARGET)?
        .browser_tabs = on;
    Ok(())
}

/// 删除第 `set` 套（其后各套前移）。
///
/// # Errors
/// 只剩一套或套不存在时返回原因。
pub fn delete_set(cfg: &mut Config, set: usize) -> Result<(), Label> {
    if cfg.switcher.sets.len() <= 1 {
        return Err(i18n::KEEP_ONE_SET);
    }
    if set >= cfg.switcher.sets.len() {
        return Err(i18n::NO_TARGET);
    }
    cfg.switcher.sets.remove(set);
    Ok(())
}

/// 切换器的显示延迟：0 到 2000 的整数毫秒。
///
/// # Errors
/// 不是该范围内的整数时返回界面文案。
pub fn set_show_delay(cfg: &mut Config, text: &str) -> Result<(), Label> {
    match text.trim().parse::<u32>() {
        Ok(v) if v <= 2000 => {
            cfg.switcher.show_delay_ms = v;
            Ok(())
        }
        _ => Err(i18n::INVALID_DELAY),
    }
}

/// 两个应用标识是否相同（不区分大小写）。
fn same_id(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// 添加切换例外：新项不在切换器中隐藏、全屏时不拦截。标识已存在时不添加并返回 `false`。
pub fn add_exception(cfg: &mut Config, id: &str) -> bool {
    if cfg.exceptions.iter().any(|e| same_id(&e.app, id)) {
        return false;
    }
    cfg.exceptions.push(Exception {
        app: id.to_owned(),
        hide: false,
        no_intercept: NoIntercept::Fullscreen,
    });
    true
}

/// 添加布局忽略应用。标识已存在时不添加并返回 `false`。
pub fn add_ignored(cfg: &mut Config, id: &str) -> bool {
    if cfg.ignored_apps.iter().any(|a| same_id(a, id)) {
        return false;
    }
    cfg.ignored_apps.push(id.to_owned());
    true
}

/// 添加悬停聚焦忽略的应用。标识已存在（不区分大小写）时不添加并返回 `false`。
pub fn add_hover_ignored(cfg: &mut Config, id: &str) -> bool {
    let list = &mut cfg.hover_focus.ignored_apps;
    if list.iter().any(|a| same_id(a, id)) {
        return false;
    }
    list.push(id.to_owned());
    true
}

/// 例外“不拦截”时机的下标，依次为 从不、位于前台时、全屏时（与 `NoIntercept` 的声明顺序一致）。
pub fn exception_mode(e: &Exception) -> usize {
    e.no_intercept as usize
}

/// 设置第 `i` 个例外的“不拦截”时机。
///
/// # Errors
/// 例外或选项不存在时返回原因。
pub fn set_exception_mode(cfg: &mut Config, i: usize, mode: usize) -> Result<(), Label> {
    let modes = [
        NoIntercept::Never,
        NoIntercept::Frontmost,
        NoIntercept::Fullscreen,
    ];
    let m = *modes.get(mode).ok_or(i18n::NO_OPTION)?;
    cfg.exceptions
        .get_mut(i)
        .ok_or(i18n::NO_TARGET)?
        .no_intercept = m;
    Ok(())
}

/// 设置第 `i` 个例外是否在切换器中隐藏。
///
/// # Errors
/// 例外不存在时返回“目标不存在”。
pub fn set_exception_hide(cfg: &mut Config, i: usize, hide: bool) -> Result<(), Label> {
    cfg.exceptions.get_mut(i).ok_or(i18n::NO_TARGET)?.hide = hide;
    Ok(())
}

/// 删除第 `i` 个例外。
///
/// # Errors
/// 例外不存在时返回“目标不存在”。
pub fn delete_exception(cfg: &mut Config, i: usize) -> Result<(), Label> {
    if i >= cfg.exceptions.len() {
        return Err(i18n::NO_TARGET);
    }
    cfg.exceptions.remove(i);
    Ok(())
}

/// 删除第 `i` 个布局忽略应用。
///
/// # Errors
/// 下标不存在时返回“目标不存在”。
pub fn delete_ignored(cfg: &mut Config, i: usize) -> Result<(), Label> {
    if i >= cfg.ignored_apps.len() {
        return Err(i18n::NO_TARGET);
    }
    cfg.ignored_apps.remove(i);
    Ok(())
}

/// 删除悬停聚焦忽略名单的第 `i` 项。
///
/// # Errors
/// 下标越界时返回 `NO_TARGET`。
pub fn delete_hover_ignored(cfg: &mut Config, i: usize) -> Result<(), Label> {
    if i >= cfg.hover_focus.ignored_apps.len() {
        return Err(i18n::NO_TARGET);
    }
    cfg.hover_focus.ignored_apps.remove(i);
    Ok(())
}

/// 导入前的预览：各类条目数、警告，以及要发给常驻进程的（规范化后的）配置。
#[derive(Clone, Debug, PartialEq)]
pub struct ImportPreview {
    pub lines: Vec<String>,
    pub warnings: Vec<String>,
    pub config: serde_json::Value,
}

/// 读入要导入的配置文本并生成预览。`windows` 为当前平台是否为 Windows，用来标出可能属于另一个平台的应用标识。
///
/// # Errors
/// 不是 JSON 时为“不是有效的 JSON：<原因>”；配置无法使用（顶层不是对象、版本过高等）时为“无法导入：<原因>”。
pub fn import_preview(text: &str, windows: bool, lang: Lang) -> Result<ImportPreview, String> {
    serde_json::from_str::<serde_json::Value>(text).map_err(|e| lang.invalid_import_json(e))?;
    let report = parse(text);
    if report.source != LoadSource::Parsed {
        return Err(lang.import_failed(&report.warnings_in(lang).join(i18n::SEPARATOR.text(lang))));
    }
    let cfg = &report.config;
    // 布局快捷键只计布局页的动作；下一块、上一块与“移到第 N 块”一起计入显示器快捷键（与设置页分页一致）。
    let bound = |displays: bool| {
        cfg.bindings
            .iter()
            .filter(|(a, b)| (a.category() == Category::Displays) == displays && b.is_some())
            .count()
    };
    let mut lines = vec![
        lang.layout_count(bound(false)),
        lang.custom_count(cfg.custom_sizes.len()),
        lang.display_count(cfg.display_shortcuts.iter().flatten().count() + bound(true)),
        lang.set_count(cfg.switcher.sets.len()),
        lang.exception_count(cfg.exceptions.len()),
        lang.ignored_count(cfg.ignored_apps.len()),
        lang.hover_ignored_count(cfg.hover_focus.ignored_apps.len()),
    ];
    if !cfg.function_keys.is_empty() {
        let n = cfg.function_keys.len();
        lines.push(match lang {
            Lang::Zh => format!("应用功能键 {n} 条"),
            Lang::En => format!("App function key rules: {n}"),
        });
    }
    let mut warnings = report.warnings_in(lang).to_vec();
    warnings.extend(
        cfg.exceptions
            .iter()
            .map(|e| e.app.as_str())
            .chain(cfg.function_keys.iter().map(|r| r.app.as_str()))
            .chain(cfg.ignored_apps.iter().map(String::as_str))
            .chain(cfg.hover_focus.ignored_apps.iter().map(String::as_str))
            .filter(|id| id.to_lowercase().ends_with(".exe") != windows)
            .map(|id| lang.foreign_app(id)),
    );
    Ok(ImportPreview {
        lines,
        warnings,
        config: to_value(cfg),
    })
}

/// 能否导出到 `dest`：与正在使用的配置文件是同一文件时不允许。两者能规范化时比较规范路径，
/// 尚不存在的文件比较“规范化的父目录 + 文件名”。
///
/// # Errors
/// 是同一文件时返回界面文案。
pub fn export_allowed(dest: &Path, config_path: &Path) -> Result<(), Label> {
    let norm = |p: &Path| {
        p.canonicalize()
            .ok()
            .or_else(|| Some(p.parent()?.canonicalize().ok()?.join(p.file_name()?)))
    };
    match (norm(dest), norm(config_path)) {
        (Some(a), Some(b)) if a == b => Err(i18n::ACTIVE_EXPORT),
        _ => Ok(()),
    }
}

/// 编辑区和已保存规则共用键帽。F13–F20 仅可作输出，不属于布局快捷键的键集。
pub fn function_keycaps(output: tabtile_core::function_keys::Output) -> Vec<String> {
    use tabtile_core::function_keys::Output;
    match output {
        Output::Shortcut(sc) => sc.keycaps(true),
        Output::Extended(m, n) => [(m.ctrl, "⌃"), (m.alt, "⌥"), (m.shift, "⇧"), (m.cmd, "⌘")]
            .into_iter()
            .filter(|(held, _)| *held)
            .map(|(_, key)| key.to_owned())
            .chain(std::iter::once(format!("F{n}")))
            .collect(),
    }
}

/// 同一应用和输入组合只有一条规则，再次保存修改输出。
pub fn save_function(cfg: &mut Config, app: &str, input: &str, output: &str) -> Result<(), Label> {
    let rule = tabtile_core::function_keys::Rule::new(app, input, output).ok_or(Label {
        zh: "请检查应用、功能键和目标快捷键，例如 ctrl+alt+shift+down。",
        en: "Check the app, function key and output shortcut, for example ctrl+alt+shift+down.",
    })?;
    if let Some(old) = cfg
        .function_keys
        .iter_mut()
        .find(|old| old.same_input(&rule))
    {
        *old = rule;
    } else {
        cfg.function_keys.push(rule);
    }
    Ok(())
}

pub fn remove_function(cfg: &mut Config, index: usize) -> Result<(), Label> {
    if index >= cfg.function_keys.len() {
        return Err(i18n::NO_TARGET);
    }
    cfg.function_keys.remove(index);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use tabtile_core::config::{Config, parse};
    use tabtile_ipc::{LoginState, PROTOCOL, ServerMsg};

    /// 记录发出的消息。
    #[derive(Default)]
    struct Sent(RefCell<Vec<ClientMsg>>);

    impl Outbox for Sent {
        fn send(&self, msg: &ClientMsg) {
            self.0.borrow_mut().push(msg.clone());
        }
    }

    fn state(cfg: &Config, paused: bool) -> State {
        State {
            lang: tabtile_core::i18n::Lang::Zh,
            config: tabtile_core::config::to_value(cfg),
            conflicts: Vec::new(),
            paused,
            accessibility: Some(true),
            screen_capture: Some(true),
            login_item: LoginState::Off,
            version: "0.1.0".into(),
            config_path: "/tmp/config.json".into(),
            app_names: Default::default(),
            config_notice: None,
            update: Default::default(),
            displays: Vec::new(),
            hyper: Default::default(),
            #[cfg(target_os = "macos")]
            function_key_notice: None,
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn capture_blocks_edits_until_its_ack() {
        let mut m = ready();
        let out = Sent::default();
        m.request(&out, |seq| ClientMsg::RecordFunction { seq });
        assert!(m.waiting && m.edit(&out, |_| Ok(())).is_err());
        m.on_state(None, state(&Config::default(), false));
        assert!(m.waiting);
        m.on_state(Some(m.seq), state(&Config::default(), false));
        assert!(!m.waiting);
        assert!(matches!(
            &out.0.borrow()[..],
            [ClientMsg::RecordFunction { seq: 1 }]
        ));
    }

    fn ready() -> Model {
        let mut m = Model::default();
        m.on_state(None, state(&Config::default(), false));
        m
    }

    /// 发出的第 i 条 Apply 里的配置。
    fn applied(sent: &Sent, i: usize) -> Config {
        match &sent.0.borrow()[i] {
            ClientMsg::Apply { config, .. } => parse(&config.to_string()).config,
            other => panic!("不是 Apply：{other:?}"),
        }
    }

    #[test]
    fn rapid_edits_not_lost() {
        let mut m = ready();
        let out = Sent::default();
        m.edit(&out, |c| set_gap(c, "8")).unwrap();
        m.edit(&out, |c| {
            c.menu_icon = false;
            Ok(())
        })
        .unwrap();
        let second = applied(&out, 1);
        assert_eq!(second.layout.gap, 8.0);
        assert!(!second.menu_icon);
        let mut only_gap = Config::default();
        only_gap.layout.gap = 8.0;
        m.on_state(Some(1), state(&only_gap, false));
        assert!(!m.cfg.menu_icon, "旧确认不覆盖本地副本");
        m.on_state(Some(2), state(&second, false));
        assert_eq!(m.cfg, second);
        assert!(!m.unacked);
    }

    #[test]
    fn save_failure_then_next_edit_keeps_both() {
        let mut m = ready();
        let out = Sent::default();
        m.edit(&out, |c| set_gap(c, "8")).unwrap();
        m.on_error("配置已生效，但保存失败：只读".into());
        let mut gap = Config::default();
        gap.layout.gap = 8.0;
        m.on_state(Some(1), state(&gap, false));
        assert_eq!(m.notice.as_deref(), Some("配置已生效，但保存失败：只读"));
        m.edit(&out, |c| {
            c.layout.gap_outer = false;
            Ok(())
        })
        .unwrap();
        let next = applied(&out, 1);
        assert_eq!(next.layout.gap, 8.0);
        assert!(!next.layout.gap_outer);
        assert_eq!(m.notice, None, "成功修改后恢复");
    }

    #[test]
    fn failed_edit_sends_nothing() {
        let mut m = ready();
        let out = Sent::default();
        assert_eq!(
            m.edit(&out, |c| set_gap(c, "abc")),
            Err("间隙须为不小于 0 的数字。")
        );
        assert_eq!(
            m.edit(&out, |c| set_gap(c, "-1")),
            Err("间隙须为不小于 0 的数字。")
        );
        assert_eq!(m.seq, 0);
        assert!(out.0.borrow().is_empty());
    }

    #[test]
    fn pushed_state_updates_flags_only_when_unacked() {
        let mut m = ready();
        let out = Sent::default();
        m.edit(&out, |c| set_gap(c, "8")).unwrap();
        m.on_state(None, state(&Config::default(), true));
        assert_eq!(m.cfg.layout.gap, 8.0, "未确认时不替换本地副本");
        assert!(m.state.as_ref().unwrap().paused);
        assert!(m.conflicts().is_empty(), "未确认时不显示冲突");
    }

    /// 常驻程序报告的一块显示器：外框为左上原点的全局坐标；左上角在 (0, 0) 的为主屏（与常驻程序的判定相同）。
    fn info(x: i32, y: i32, w: i32, h: i32) -> tabtile_ipc::DisplayInfo {
        tabtile_ipc::DisplayInfo {
            frame: Rect { x, y, w, h },
            primary: x == 0 && y == 0,
        }
    }

    /// 示意图按常驻程序给的顺序编号、不重新排序（与按键时的编号一致）；按包围盒归一化后最右边为 1。
    #[test]
    fn display_boxes_follow_server_order() {
        let boxes = display_boxes(&[info(0, 0, 2000, 1000), info(-1000, 0, 1000, 1000)]);
        assert_eq!(boxes.iter().map(|b| b.number).collect::<Vec<_>>(), [1, 2]);
        assert!(boxes[0].x > boxes[1].x);
        let right = boxes.iter().map(|b| b.x + b.w).fold(0.0, f32::max);
        assert!((right - 1.0).abs() < 1e-6, "{right}");
        assert!(boxes[0].primary && !boxes[1].primary);
        assert!(display_boxes(&[]).is_empty());
    }

    /// 行数取已连接块数与已配置的最大序号中的较大者；超出已连接块数的行标为未连接，快捷键保留。
    #[test]
    fn display_rows_mark_disconnected() {
        let sc = |s: &str| s.parse::<Shortcut>().unwrap();
        let cfg = Config {
            display_shortcuts: vec![
                Some(sc("ctrl+alt+shift+1")),
                None,
                Some(sc("ctrl+alt+shift+3")),
            ],
            ..Config::default()
        };
        let rows = display_rows(&cfg, &[], 2, None, true, Lang::Zh);
        assert_eq!(rows.len(), 3);
        assert!(rows[0].connected && rows[1].connected && !rows[2].connected);
        assert_eq!(rows[2].row.label, "移到第 3 块显示器");
        assert_eq!(rows[2].row.target, BindingTarget::Display(2));
        assert!(!rows[2].row.keys.is_empty());
        assert_eq!(
            display_rows(&Config::default(), &[], 3, None, true, Lang::Zh).len(),
            3
        );
    }

    /// 正在为第 2 块录制时拔掉它：这一行先保留（标未连接），录制提示不随行数减少而消失。
    #[test]
    fn display_rows_keep_recording_row() {
        let rows = display_rows(
            &Config::default(),
            &[],
            1,
            Some(BindingTarget::Display(1)),
            true,
            Lang::Zh,
        );
        assert_eq!(rows.len(), 2);
        assert!(rows[0].connected && !rows[1].connected);
    }

    /// 录制失败的原因挂在目标行下方；目标行在录制结束后不再显示（录制中拔掉了这块屏、且它原本没有绑定）时，
    /// 改为显示在状态栏，用户仍能看到组合键为什么没有保存。
    #[test]
    fn failed_recording_for_vanished_row_goes_to_notice() {
        let conflict = RecordOutcome::Conflict {
            shortcut: "ctrl+alt+2".into(),
            reason: "与「贴上」重复".into(),
        };
        let mut m = ready();
        let out = Sent::default();
        m.state.as_mut().unwrap().displays = vec![info(0, 0, 1000, 800)];
        m.record(&out, BindingTarget::Display(1));
        m.on_recorded(&conflict);
        assert_eq!(m.notice.as_deref(), Some("与「贴上」重复"));
        assert_eq!(m.record_note, None);
        let mut m = ready();
        m.state.as_mut().unwrap().displays = vec![info(0, 0, 1000, 800)];
        m.record(&out, BindingTarget::Display(0));
        m.on_recorded(&conflict);
        assert_eq!(m.notice, None);
        assert_eq!(
            m.record_note,
            Some(RecordNote {
                target: BindingTarget::Display(0),
                reason: "与「贴上」重复".into(),
                shortcut: Some("ctrl+alt+2".parse().unwrap()),
            })
        );
    }

    /// 录制中收到不带确认号的推送状态（如显示器页每秒的轮询），录制状态不受影响。
    #[test]
    fn polling_state_keeps_recording() {
        let mut m = ready();
        let out = Sent::default();
        m.record(&out, BindingTarget::Display(1));
        m.on_state(None, state(&Config::default(), false));
        assert_eq!(m.recording, Some(BindingTarget::Display(1)));
    }

    #[test]
    fn record_pending_blocks_edits() {
        let mut m = ready();
        let out = Sent::default();
        m.request(&out, |seq| ClientMsg::Record {
            seq,
            target: tabtile_core::binding::BindingTarget::NewSwitcherSet,
        });
        assert!(m.waiting);
        assert_eq!(
            m.edit(&out, |c| set_gap(c, "8")),
            Err("请等待当前操作完成。")
        );
        assert_eq!(out.0.borrow().len(), 1);
        let mut recorded = Config::default();
        recorded
            .switcher
            .sets
            .push(recorded.switcher.sets[0].clone());
        m.on_state(Some(1), state(&recorded, false));
        assert_eq!(m.cfg.switcher.sets.len(), 4);
        assert!(!m.waiting);
        assert!(m.edit(&out, |c| set_gap(c, "8")).is_ok());
    }

    #[test]
    fn no_edit_before_first_state() {
        let mut m = Model::default();
        let out = Sent::default();
        assert_eq!(m.edit(&out, |c| set_gap(c, "8")), Err("正在读取设置…"));
        assert!(out.0.borrow().is_empty());
    }

    #[test]
    fn protocol_mismatch_blocks_edits() {
        assert_eq!(
            on_hello(&ServerMsg::Hello { protocol: PROTOCOL }),
            Hello::Ok
        );
        assert_eq!(
            on_hello(&ServerMsg::Hello {
                protocol: PROTOCOL + 1
            }),
            Hello::Mismatch(Some(PROTOCOL + 1))
        );
        let mut m = Model::default();
        let out = Sent::default();
        assert!(m.edit(&out, |c| set_gap(c, "8")).is_err());
        assert!(out.0.borrow().is_empty());
    }

    /// 不能从非握手消息推断对端版本。
    #[test]
    fn non_hello_has_no_protocol() {
        assert_eq!(
            on_hello(&ServerMsg::Raise { page: None }),
            Hello::Mismatch(None)
        );
    }

    // ---- 布局快捷键与自定义尺寸 ----

    fn custom(name: &str) -> CustomSize {
        CustomSize {
            name: name.into(),
            shortcut: None,
            position: Position::Center,
            width: Some(0.5),
            height: None,
            display: TargetDisplay::Same,
        }
    }

    fn form(name: &str, width: &str, index: &str, display: usize) -> CustomForm {
        CustomForm {
            name: name.into(),
            width: width.into(),
            height: String::new(),
            position: 0,
            x: "0".into(),
            y: "0".into(),
            display,
            index: index.into(),
        }
    }

    #[test]
    fn binding_rows_exclude_display_actions() {
        let mut cfg = Config::default();
        cfg.bindings.insert(Action::MoveUp, None);
        let rows = binding_rows(&cfg, &[], true, Lang::Zh);
        assert_eq!(rows.len(), 38);
        let mut cats: Vec<&str> = Vec::new();
        for a in Action::ALL {
            let c = a.category().label(tabtile_core::i18n::Lang::Zh);
            if a.category() != Category::Displays && !cats.contains(&c) {
                cats.push(c);
            }
        }
        let mut seen: Vec<&str> = Vec::new();
        for r in &rows {
            if !seen.contains(&r.category.as_str()) {
                seen.push(&r.category);
            }
        }
        assert_eq!(seen, cats);
        assert_eq!(seen.len(), 9);
        let up = rows
            .iter()
            .find(|r| r.target == BindingTarget::Action(Action::MoveUp))
            .unwrap();
        assert_eq!(up.key, "未设置");
        assert_eq!(up.label, "贴上");
    }

    /// 显示器页顶部的两行：移到下一块、上一块显示器，目标仍是布局动作。
    #[test]
    fn adjacent_rows_are_next_and_previous() {
        let rows = adjacent_rows(&Config::default(), &[], true, Lang::Zh);
        assert_eq!(
            rows.iter().map(|r| r.target).collect::<Vec<_>>(),
            [
                BindingTarget::Action(Action::NextDisplay),
                BindingTarget::Action(Action::PreviousDisplay)
            ]
        );
        assert_eq!(
            rows.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(),
            ["移到下一块显示器", "移到上一块显示器"]
        );
        assert!(rows.iter().all(|r| !r.keys.is_empty()));
    }

    #[test]
    fn conflict_shown_on_its_row() {
        let conflicts = [ConflictInfo {
            target: BindingTarget::Action(Action::LeftHalf),
            shortcut: "ctrl+alt+left".into(),
            reason: "已被系统或其他程序占用".into(),
        }];
        let rows = binding_rows(&Config::default(), &conflicts, true, Lang::Zh);
        let with: Vec<&str> = rows
            .iter()
            .filter(|r| !r.conflict.is_empty())
            .map(|r| r.label.as_str())
            .collect();
        assert_eq!(with, vec!["左半"]);
    }

    /// 已绑定的动作带键帽，未绑定的键帽为空、文字为“未设置”。
    #[test]
    fn binding_rows_carry_keycaps() {
        let cfg = Config {
            bindings: tabtile_core::config::default_bindings(false),
            ..Config::default()
        };
        let rows = binding_rows(&cfg, &[], true, Lang::Zh);
        let row = |label: &str| rows.iter().find(|r| r.label == label).unwrap();
        assert_eq!(row("左半").keys, ["⌃", "⇧", "⌘", "←"]);
        assert!(row("居中半屏").keys.is_empty());
        assert_eq!(row("居中半屏").key, "未设置");
    }

    #[test]
    fn filter_matches_label_and_category() {
        let rows = binding_rows(&Config::default(), &[], true, Lang::Zh);
        assert_eq!(filter_rows(&rows, "贴").len(), 4);
        let halves = filter_rows(&rows, "半屏");
        assert!(halves.iter().all(|r| r.category == "半屏") && !halves.is_empty());
        assert_eq!(filter_rows(&rows, "  ").len(), 38);
    }

    #[test]
    fn validate_custom_messages() {
        assert_eq!(
            validate_custom(&form("", "", "1", 0), None).map_err(|e| e.zh),
            Err("请输入名称。")
        );
        assert_eq!(
            validate_custom(&form("a", "0", "1", 0), None).map_err(|e| e.zh),
            Err("宽高必须大于零，或留空。")
        );
        assert_eq!(
            validate_custom(&form("a", "", "0", 3), None).map_err(|e| e.zh),
            Err("显示器序号须为正整数。")
        );
        let mut f = form(" 居中 ", "0.5", "2", 3);
        f.position = 9;
        f.x = "10".into();
        f.y = "20".into();
        let keep = Some("ctrl+alt+m".parse().unwrap());
        let got = validate_custom(&f, keep).unwrap();
        assert_eq!(got.name, "居中");
        assert_eq!(got.width, Some(0.5));
        assert_eq!(got.height, None);
        assert_eq!(got.position, Position::Origin { x: 10.0, y: 20.0 });
        assert_eq!(got.display, TargetDisplay::Index(1));
        assert_eq!(got.shortcut, keep);
        assert_eq!(custom_form(&got), f_normalized(&f));
    }

    /// 校验后再转回表单：名称去掉首尾空白。
    fn f_normalized(f: &CustomForm) -> CustomForm {
        CustomForm {
            name: f.name.trim().into(),
            ..f.clone()
        }
    }

    #[test]
    fn delete_custom_shifts_rows() {
        let mut cfg = Config {
            custom_sizes: vec![custom("a"), custom("b"), custom("c")],
            ..Config::default()
        };
        delete_custom(&mut cfg, 0).unwrap();
        let conflicts = [ConflictInfo {
            target: BindingTarget::Custom(0),
            shortcut: "ctrl+alt+b".into(),
            reason: "与「左半」重复".into(),
        }];
        let rows = custom_rows(&cfg, &conflicts, true, Lang::Zh);
        let targets: Vec<_> = rows.iter().map(|r| r.target).collect();
        assert_eq!(
            targets,
            vec![BindingTarget::Custom(0), BindingTarget::Custom(1)]
        );
        assert_eq!(rows[0].label, "b");
        assert_eq!(rows[0].conflict, "与「左半」重复");
        assert!(rows[1].conflict.is_empty());
        assert!(delete_custom(&mut cfg, 5).is_err());
    }

    #[test]
    fn record_reason_stays_until_next_action() {
        let sent = Sent::default();
        let mut m = Model::default();
        m.on_state(None, state(&Config::default(), false));
        let target = BindingTarget::Action(Action::LeftHalf);
        m.record(&sent, target);
        assert_eq!(m.recording, Some(target));
        assert!(m.waiting);
        assert!(matches!(
            sent.0.borrow().last(),
            Some(ClientMsg::Record { seq: 1, target: t }) if *t == target
        ));
        m.on_recorded(&RecordOutcome::Conflict {
            shortcut: "ctrl+alt+left".into(),
            reason: "与「左半」重复".into(),
        });
        assert_eq!(m.recording, None);
        assert_eq!(m.record_note.as_ref().map(|n| n.target), Some(target));
        m.on_state(Some(1), state(&Config::default(), false));
        assert_eq!(m.record_note.as_ref().map(|n| n.target), Some(target));
        m.edit(&sent, |c| {
            c.menu_icon = false;
            Ok(())
        })
        .unwrap();
        assert_eq!(m.record_note, None);
        m.record(&sent, target);
        m.on_recorded(&RecordOutcome::Saved {
            shortcut: "ctrl+alt+u".into(),
        });
        assert_eq!(m.record_note, None);
    }

    // ---- 录到的组合被占用 ----

    /// 第 1 块显示器用 ✦1、自定义尺寸用 ⌃⇧⌘1，切换器只有一套、用 ⌃⌥K；Hyper Key 已开启。
    fn taken_cfg() -> Config {
        let mut cfg = Config::default();
        // 两个平台的默认布局快捷键不同，清空后占用者只来自这里的设置。
        cfg.bindings.values_mut().for_each(|v| *v = None);
        cfg.hyper.key = Some(HyperKey::RightAlt);
        cfg.display_shortcuts = vec![Some(HYPER_1.parse().unwrap())];
        cfg.custom_sizes = vec![CustomSize {
            name: "IM".into(),
            shortcut: Some(IM.parse().unwrap()),
            position: Position::Top,
            width: Some(0.6),
            height: Some(0.9),
            display: TargetDisplay::Same,
        }];
        cfg.switcher.sets.truncate(1);
        cfg.switcher.sets[0].shortcut = "ctrl+alt+k".parse().unwrap();
        cfg
    }

    const HYPER_1: &str = "ctrl+alt+shift+cmd+1";
    const IM: &str = "ctrl+shift+cmd+1";

    /// 为 `target` 录到 `sc`、常驻进程报冲突之后，录制框下方的提示。
    fn taken_note(cfg: &Config, target: BindingTarget, sc: &str, mac: bool) -> Note {
        let mut m = ready();
        m.cfg = cfg.clone();
        m.record(&Sent::default(), target);
        m.on_recorded(&RecordOutcome::Conflict {
            shortcut: sc.into(),
            reason: "原因".into(),
        });
        m.note(target, "未生效".into(), mac)
    }

    /// 同上，只取能否交换、能否用到这里。
    fn offers(cfg: &Config, target: BindingTarget, sc: &str, mac: bool) -> (bool, bool) {
        let n = taken_note(cfg, target, sc, mac);
        (n.can_swap, n.can_take)
    }

    /// 占用者是布局快捷键时可以交换或用到这里；这里原本没有快捷键时没有可换的，只能用到这里。
    #[test]
    fn taken_by_layout_offers_swap_and_take() {
        let mut cfg = taken_cfg();
        let both = Note {
            text: "✦1 已用于「移到第 1 块显示器」，没有保存".into(),
            can_swap: true,
            can_take: true,
        };
        let take = Note {
            can_swap: false,
            ..both.clone()
        };
        assert_eq!(
            taken_note(&cfg, BindingTarget::Custom(0), HYPER_1, true),
            both
        );
        assert_eq!(
            offers(&cfg, BindingTarget::NewSwitcherSet, IM, true),
            (false, true)
        );
        cfg.custom_sizes[0].shortcut = None;
        assert_eq!(
            taken_note(&cfg, BindingTarget::Custom(0), HYPER_1, true),
            take
        );
    }

    /// 切换器每套必须有组合键，占用者是切换器时只能交换；新增的一套还没有组合键，没有可用的处理。
    #[test]
    fn taken_by_switcher_offers_only_swap() {
        let cfg = taken_cfg();
        let offers = |t, sc| offers(&cfg, t, sc, true);
        assert_eq!(
            offers(BindingTarget::Custom(0), "ctrl+alt+k"),
            (true, false)
        );
        assert_eq!(
            offers(BindingTarget::NewSwitcherSet, "ctrl+alt+k"),
            (false, false)
        );
    }

    /// 处理后有一边用不了的不给：✦ 组合不给切换器；系统自带的切换组合只有切换器能接管，不给布局快捷键。
    #[test]
    fn unusable_results_are_not_offered() {
        let mut cfg = taken_cfg();
        let (set, custom) = (BindingTarget::SwitcherSet(0), BindingTarget::Custom(0));
        assert_eq!(
            offers(&cfg, BindingTarget::Display(0), "ctrl+alt+k", true),
            (false, false)
        );
        assert_eq!(offers(&cfg, set, HYPER_1, true), (false, false));
        assert_eq!(offers(&cfg, set, IM, true), (true, true));
        for (sc, mac) in [("cmd+tab", true), ("alt+tab", false), ("cmd+tab", false)] {
            cfg.switcher.sets[0].shortcut = sc.parse().unwrap();
            assert_eq!(offers(&cfg, custom, sc, mac), (false, false), "{sc} {mac}");
            assert_eq!(offers(&cfg, set, IM, mac), (false, true), "{sc} {mac}");
        }
        cfg.switcher.sets[0].shortcut = "alt+tab".parse().unwrap();
        assert_eq!(offers(&cfg, custom, "alt+tab", true), (true, false));
        cfg.switcher.sets.push(cfg.switcher.sets[0].clone());
        cfg.switcher.sets[1].shortcut = "cmd+tab".parse().unwrap();
        assert_eq!(offers(&cfg, set, "cmd+tab", true), (true, false));
    }

    /// 被系统或其他程序占用（本程序里没有占用者）时照原因显示，没有可用的处理；其他录制框仍显示自己的未生效原因。
    #[test]
    fn taken_by_others_offers_nothing() {
        let cfg = taken_cfg();
        let plain = |text: &str| Note {
            text: text.into(),
            ..Note::default()
        };
        assert_eq!(
            taken_note(&cfg, BindingTarget::Custom(0), "ctrl+alt+shift+cmd+9", true),
            plain("原因")
        );
        let mut m = ready();
        m.cfg = cfg;
        assert_eq!(
            m.note(BindingTarget::Custom(0), "未生效".into(), true),
            plain("未生效")
        );
    }

    /// 交换：两个快捷键互换；用到这里：占用者变为未设置，其余快捷键不动。
    #[test]
    fn resolve_swaps_or_takes() {
        let sc = |s: &str| Some(s.parse::<Shortcut>().unwrap());
        let (custom, display) = (BindingTarget::Custom(0), BindingTarget::Display(0));
        let run = |target, key: &str, how| {
            let mut cfg = taken_cfg();
            resolve_conflict(&mut cfg, target, key.parse().unwrap(), how).unwrap();
            cfg
        };
        let cfg = run(custom, HYPER_1, Resolve::Swap);
        assert_eq!(binding(&cfg, custom), sc(HYPER_1));
        assert_eq!(binding(&cfg, display), sc(IM));
        let cfg = run(custom, HYPER_1, Resolve::Take);
        assert_eq!(binding(&cfg, custom), sc(HYPER_1));
        assert_eq!(binding(&cfg, display), None);
        let set = BindingTarget::SwitcherSet(0);
        let cfg = run(custom, "ctrl+alt+k", Resolve::Swap);
        assert_eq!(binding(&cfg, custom), sc("ctrl+alt+k"));
        assert_eq!(binding(&cfg, set), sc(IM));
        let cfg = run(BindingTarget::NewSwitcherSet, IM, Resolve::Take);
        assert_eq!(cfg.switcher.sets.last().map(|s| s.shortcut), sc(IM));
        assert_eq!(cfg.switcher.sets.len(), taken_cfg().switcher.sets.len() + 1);
        assert_eq!(binding(&cfg, custom), None);
    }

    // ---- 切换器、例外应用、导入导出 ----

    #[test]
    fn set_field_round_trips() {
        let mut cfg = Config::default();
        let fields = [
            SetField::Apps,
            SetField::Screens,
            SetField::Desktops,
            SetField::Minimized,
            SetField::Hidden,
            SetField::Fullscreen,
            SetField::Windowless,
            SetField::Order,
            SetField::Style,
            SetField::OnRelease,
        ];
        for field in fields {
            for i in 0..options(field).len() {
                set_field(&mut cfg, 0, field, i).unwrap();
                assert_eq!(field_index(&cfg, 0, field), i, "{field:?} {i}");
            }
        }
        assert_eq!(
            options(SetField::Order)
                .iter()
                .map(|s| s.zh)
                .collect::<Vec<_>>(),
            ["最近使用优先", "最近创建优先", "按名称"]
        );
        assert!(set_field(&mut cfg, 9, SetField::Apps, 0).is_err());
    }

    #[test]
    fn show_hints_toggles_per_set() {
        let mut cfg = Config::default();
        set_show_hints(&mut cfg, 1, false).unwrap();
        assert!(!cfg.switcher.sets[1].show_hints);
        assert!(cfg.switcher.sets[0].show_hints);
    }

    #[test]
    fn browser_tabs_toggles_per_set() {
        let mut cfg = Config::default();
        set_browser_tabs(&mut cfg, 2, false).unwrap();
        assert!(!cfg.switcher.sets[2].browser_tabs);
        assert!(cfg.switcher.sets[0].browser_tabs);
        assert_eq!(set_browser_tabs(&mut cfg, 9, true), Err(i18n::NO_TARGET));
    }

    #[test]
    fn group_by_app_toggles_per_set() {
        let mut cfg = Config::default();
        set_group_by_app(&mut cfg, 1, true).unwrap();
        assert!(cfg.switcher.sets[1].group_by_app);
        assert!(!cfg.switcher.sets[0].group_by_app);
        assert_eq!(set_group_by_app(&mut cfg, 9, true), Err(i18n::NO_TARGET));
    }

    #[test]
    fn delete_last_set_refused() {
        let mut cfg = Config::default();
        cfg.switcher.sets.truncate(1);
        assert_eq!(
            delete_set(&mut cfg, 0).map_err(|e| e.zh),
            Err("至少保留一套切换快捷键。")
        );
        assert_eq!(cfg.switcher.sets.len(), 1);
    }

    #[test]
    fn delete_middle_set_shifts_rows() {
        let mut cfg = Config::default();
        let mut extra = cfg.switcher.sets[0].clone();
        extra.shortcut = "ctrl+alt+shift+tab".parse().unwrap();
        extra.style = Style::List;
        cfg.switcher.sets.push(extra.clone());
        delete_set(&mut cfg, 1).unwrap();
        assert_eq!(cfg.switcher.sets.len(), 3);
        assert_eq!(cfg.switcher.sets[2], extra);
    }

    #[test]
    fn show_delay_validates() {
        let mut cfg = Config::default();
        set_show_delay(&mut cfg, "0").unwrap();
        assert_eq!(cfg.switcher.show_delay_ms, 0);
        set_show_delay(&mut cfg, " 2000 ").unwrap();
        assert_eq!(cfg.switcher.show_delay_ms, 2000);
        for bad in ["2001", "-1", "x", ""] {
            assert_eq!(
                set_show_delay(&mut cfg, bad).map_err(|e| e.zh),
                Err("显示延迟须为 0 到 2000 毫秒。"),
                "{bad}"
            );
        }
        assert_eq!(cfg.switcher.show_delay_ms, 2000);
    }

    #[test]
    fn function_keys_edit_only_the_exact_input() {
        let mut c = Config::default();
        save_function(&mut c, "a", "F4", "").unwrap();
        save_function(&mut c, "a", "Shift+F4", "shift+f16").unwrap();
        save_function(&mut c, "b", "f4", "").unwrap();
        save_function(&mut c, "A", "F4", "f16").unwrap();
        assert!(save_function(&mut c, "a", "F4", "invalid").is_err());
        assert_eq!(c.function_keys.len(), 3);
        assert_eq!(c.function_keys[0].to.to_string(), "f16");
        assert_eq!(c.function_keys[1].to.to_string(), "shift+f16");
        assert!(c.function_keys[2].standard());
        assert!(remove_function(&mut c, 3).is_err());
        remove_function(&mut c, 0).unwrap();
        assert_eq!(c.function_keys.len(), 2);
        let preview = import_preview(&to_value(&c).to_string(), false, Lang::Zh).unwrap();
        assert_eq!(preview.lines.last().unwrap(), "应用功能键 2 条");
    }

    #[test]
    fn add_exception_dedups_case_insensitive() {
        let mut cfg = Config {
            exceptions: vec![Exception {
                app: "com.example.App".into(),
                hide: true,
                no_intercept: NoIntercept::Never,
            }],
            ..Config::default()
        };
        assert!(!add_exception(&mut cfg, "COM.EXAMPLE.APP"));
        assert!(add_exception(&mut cfg, "com.example.other"));
        assert_eq!(
            cfg.exceptions[1],
            Exception {
                app: "com.example.other".into(),
                hide: false,
                no_intercept: NoIntercept::Fullscreen,
            }
        );
        assert!(add_ignored(&mut cfg, "Code.exe"));
        assert!(!add_ignored(&mut cfg, "code.EXE"));
        assert_eq!(cfg.ignored_apps, ["Code.exe"]);
    }

    #[test]
    fn exception_edits_by_index() {
        let mut cfg = Config {
            exceptions: Vec::new(),
            ignored_apps: vec!["a.exe".into(), "b.exe".into()],
            ..Config::default()
        };
        add_exception(&mut cfg, "x");
        add_exception(&mut cfg, "y");
        set_exception_mode(&mut cfg, 1, 1).unwrap();
        set_exception_hide(&mut cfg, 1, true).unwrap();
        assert_eq!(cfg.exceptions[1].no_intercept, NoIntercept::Frontmost);
        assert!(cfg.exceptions[1].hide);
        assert_eq!(exception_mode(&cfg.exceptions[1]), 1);
        delete_exception(&mut cfg, 0).unwrap();
        assert_eq!(cfg.exceptions[0].app, "y");
        delete_ignored(&mut cfg, 0).unwrap();
        assert_eq!(cfg.ignored_apps, ["b.exe"]);
        assert!(delete_exception(&mut cfg, 5).is_err());
        assert!(set_exception_mode(&mut cfg, 5, 0).is_err());
    }

    #[test]
    fn import_preview_counts_and_warnings() {
        let mut v = to_value(&Config::default());
        v["bindings"]["no_such_action"] = "ctrl+alt+q".into();
        let p = import_preview(&v.to_string(), cfg!(windows), Lang::Zh).unwrap();
        // 布局快捷键只计布局页的 38 个动作；下一块、上一块计入显示器快捷键。
        let bound = Config::default()
            .bindings
            .iter()
            .filter(|(a, b)| a.category() != Category::Displays && b.is_some())
            .count();
        assert_eq!(p.lines[0], format!("布局快捷键 {bound} 个"));
        assert_eq!(p.lines.len(), 7);
        assert_eq!(p.lines[2], "显示器快捷键 2 个");
        assert_eq!(p.lines[3], "切换快捷键 3 套");
        assert_eq!(p.warnings.len(), 1, "{:?}", p.warnings);
        assert_eq!(parse(&p.config.to_string()).warnings, Vec::<String>::new());
    }

    /// 导入预览列出显示器页上的快捷键数：已录的“移到第 N 块”加上已绑定的下一块、上一块。
    #[test]
    fn import_preview_counts_display_shortcuts() {
        let sc = |s: &str| s.parse::<Shortcut>().unwrap();
        let cfg = Config {
            display_shortcuts: vec![Some(sc("ctrl+alt+1")), None, Some(sc("ctrl+alt+3"))],
            ..Config::default()
        };
        let p = import_preview(&to_value(&cfg).to_string(), cfg!(windows), Lang::Zh).unwrap();
        assert_eq!(p.lines[2], "显示器快捷键 4 个");
    }

    #[test]
    fn import_preview_flags_foreign_ids() {
        let mac_ids = Config {
            exceptions: vec![Exception {
                app: "com.apple.Safari".into(),
                hide: false,
                no_intercept: NoIntercept::Fullscreen,
            }],
            ..Config::default()
        };
        let p = import_preview(&to_value(&mac_ids).to_string(), true, Lang::Zh).unwrap();
        assert!(
            p.warnings
                .contains(&"这个应用标识可能属于另一个平台：com.apple.Safari".to_owned()),
            "{:?}",
            p.warnings
        );
        let win_ids = Config {
            exceptions: Vec::new(),
            ignored_apps: vec!["mstsc.exe".into()],
            ..Config::default()
        };
        let p = import_preview(&to_value(&win_ids).to_string(), false, Lang::Zh).unwrap();
        assert_eq!(p.warnings, ["这个应用标识可能属于另一个平台：mstsc.exe"]);
    }

    /// 悬停聚焦各行的编辑：开关按下标改对应字段，等待时间与暂停键按下拉序号改，越界时报错且不改。
    #[test]
    fn hover_settings_edits() {
        use tabtile_core::hover_focus::PauseKey;
        let mut c = Config::default();
        for (i, on) in [(0, true), (1, false), (2, true), (3, true), (4, true)] {
            assert_eq!(set_hover_toggle(&mut c, i, on), Ok(()));
        }
        let h = &c.hover_focus;
        assert!(h.enabled && !h.require_stop && h.require_multiple_displays);
        assert!(h.require_display_change && h.ignore_space_change);
        assert!(set_hover_toggle(&mut c, 5, true).is_err());
        assert_eq!(set_hover_delay(&mut c, 2), Ok(()));
        assert_eq!(c.hover_focus.delay_ms, 200);
        assert!(set_hover_delay(&mut c, 9).is_err());
        assert_eq!(c.hover_focus.delay_ms, 200);
        assert_eq!(set_hover_pause_key(&mut c, 2), Ok(()));
        assert_eq!(c.hover_focus.pause_key, PauseKey::Off);
        assert!(set_hover_pause_key(&mut c, 3).is_err());
        assert_eq!(hover_delay_index(400), 3);
        assert_eq!(hover_key_index(PauseKey::Alt), 1);
    }

    /// 悬停聚焦忽略名单：不区分大小写判重，删除越界时报错；导入预览计数并提示其他平台的标识。
    #[test]
    fn hover_ignored_add_delete() {
        let mut c = Config::default();
        assert!(add_hover_ignored(&mut c, "com.a"));
        assert!(!add_hover_ignored(&mut c, "COM.A"));
        let p = import_preview(&to_value(&c).to_string(), true, Lang::Zh).unwrap();
        assert!(
            p.lines.contains(&"悬停聚焦忽略应用 1 个".to_owned()),
            "{:?}",
            p.lines
        );
        assert!(
            p.warnings
                .contains(&"这个应用标识可能属于另一个平台：com.a".to_owned()),
            "{:?}",
            p.warnings
        );
        assert!(delete_hover_ignored(&mut c, 3).is_err());
        assert_eq!(delete_hover_ignored(&mut c, 0), Ok(()));
        assert!(c.hover_focus.ignored_apps.is_empty());
    }

    #[test]
    fn import_preview_rejects_unreadable() {
        let e = import_preview("{", false, Lang::Zh).unwrap_err();
        assert!(e.starts_with("不是有效的 JSON："), "{e}");
        let e = import_preview("[]", false, Lang::Zh).unwrap_err();
        assert!(e.starts_with("无法导入："), "{e}");
        let mut v = to_value(&Config::default());
        v["version"] = 2.into();
        let e = import_preview(&v.to_string(), false, Lang::Zh).unwrap_err();
        assert!(e.starts_with("无法导入："), "{e}");
    }

    #[test]
    fn export_to_active_config_refused() {
        let dir =
            std::env::temp_dir().join(format!("tabtile-settings-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let real = dir.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let config = real.join("config.json");
        std::fs::write(&config, "{}").unwrap();
        let refused = Err("不能导出到正在使用的配置文件，请另选位置。");
        assert_eq!(export_allowed(&config, &config).map_err(|e| e.zh), refused);
        assert_eq!(export_allowed(&real.join("other.json"), &config), Ok(()));
        #[cfg(unix)]
        {
            let link = dir.join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert_eq!(
                export_allowed(&link.join("config.json"), &config).map_err(|e| e.zh),
                refused
            );
            assert_eq!(export_allowed(&link.join("new.json"), &config), Ok(()));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- 自定义尺寸编辑框的解释文字与预览 ----

    fn sized(width: &str, height: &str, position: usize) -> CustomForm {
        CustomForm {
            name: String::new(),
            width: width.into(),
            height: height.into(),
            position,
            x: "0".into(),
            y: "0".into(),
            display: 0,
            index: "1".into(),
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    const SCREEN: (f64, f64) = (1440.0, 900.0);

    #[test]
    fn size_hint_texts() {
        let ok = |t: &str| (t.to_owned(), false);
        assert_eq!(
            size_hint("0.8", Axis::Width, true, Lang::Zh),
            ok("= 可用区域宽度的 80%")
        );
        assert_eq!(
            size_hint("1", Axis::Height, true, Lang::Zh),
            ok("= 可用区域高度的 100%")
        );
        assert_eq!(
            size_hint("1200", Axis::Width, true, Lang::Zh),
            ok("= 1200 pt")
        );
        assert_eq!(
            size_hint("1200", Axis::Width, false, Lang::Zh),
            ok("= 1200 DIP")
        );
        assert_eq!(
            size_hint("", Axis::Width, true, Lang::Zh),
            ok("保持当前宽度")
        );
        assert_eq!(
            size_hint("  ", Axis::Height, true, Lang::Zh),
            ok("保持当前高度")
        );
        assert_eq!(
            size_hint("  0.5 ", Axis::Width, true, Lang::Zh),
            size_hint("0.5", Axis::Width, true, Lang::Zh)
        );
        for bad in ["0", "0.", "-1", "abc", "."] {
            assert_eq!(
                size_hint(bad, Axis::Width, true, Lang::Zh),
                ("须为大于零的数字".to_owned(), true),
                "{bad}"
            );
        }
    }

    #[test]
    fn preview_ratio_center() {
        let p = preview(&sized("0.8", "0.5", 0), SCREEN).unwrap();
        assert!(close(p.x, 0.1) && close(p.y, 0.25), "{p:?}");
        assert!(close(p.w, 0.8) && close(p.h, 0.5), "{p:?}");
        assert!(!p.keep_w && !p.keep_h);
    }

    #[test]
    fn preview_keep_height_top() {
        let p = preview(&sized("1200", "", 1), SCREEN).unwrap();
        assert!(close(p.w, 1200.0 / 1440.0) && close(p.h, 0.5), "{p:?}");
        assert!(close(p.x, 120.0 / 1440.0) && close(p.y, 0.0), "{p:?}");
        assert!(p.keep_h && !p.keep_w);
    }

    #[test]
    fn preview_both_empty_center() {
        let p = preview(&sized("", "", 0), SCREEN).unwrap();
        assert!(close(p.x, 0.25) && close(p.y, 0.25), "{p:?}");
        assert!(close(p.w, 0.5) && close(p.h, 0.5), "{p:?}");
        assert!(p.keep_w && p.keep_h);
    }

    #[test]
    fn preview_clamped_to_screen() {
        let p = preview(&sized("3000", "0.5", 3), SCREEN).unwrap();
        assert!(close(p.w, 1.0) && close(p.x, 0.0), "{p:?}");
    }

    #[test]
    fn preview_origin_shifted_inside() {
        let mut f = sized("0.5", "0.5", 9);
        f.x = "1000".into();
        f.y = "800".into();
        let p = preview(&f, SCREEN).unwrap();
        assert!(p.x + p.w <= 1.0 + 1e-9 && p.y + p.h <= 1.0 + 1e-9, "{p:?}");
        assert!(close(p.x, 0.5) && close(p.y, 0.5), "{p:?}");
    }

    #[test]
    fn preview_invalid_is_none() {
        assert_eq!(preview(&sized("abc", "0.5", 0), SCREEN), None);
        assert!(preview(&sized("0.5", "0.5", 0), SCREEN).is_some());
    }

    #[test]
    fn field_text_writes_only_on_change() {
        let mut t = FieldText::default();
        assert_eq!(t.update("0".into()), Some("0".to_owned()));
        // 数值没变（例如收到别的修改的回执）：不回写，输入框里正在输入的文字保留。
        assert_eq!(t.update("0".into()), None);
        assert_eq!(t.update("4".into()), Some("4".to_owned()));
        // 输入被拒或需要规范化时强制回写一次。
        t.reset();
        assert_eq!(t.update("4".into()), Some("4".to_owned()));
    }

    #[test]
    fn layout_hint_flags_origin_and_index() {
        let mut f = sized("0.5", "0.5", 9);
        f.x = "a".into();
        assert_eq!(layout_hint(&f, Lang::Zh), "原点 X、Y 须为数字。");
        f.position = 0;
        assert_eq!(layout_hint(&f, Lang::Zh), "", "不是自定义原点时不检查原点");
        let mut g = sized("0.5", "0.5", 0);
        g.display = 3;
        g.index = "0".into();
        assert_eq!(layout_hint(&g, Lang::Zh), "显示器序号须为正整数。");
        g.index = "2".into();
        assert_eq!(layout_hint(&g, Lang::Zh), "");
        // 名称为空不算错误（预览与即时提示都不要求名称）。
        assert_eq!(layout_hint(&sized("0.5", "0.5", 0), Lang::Zh), "");
    }

    #[test]
    fn toggle_drag_mod_validates() {
        use tabtile_core::drag::{DragKind, default_drag, mods_text};
        let mut c = Config {
            mouse_drag: default_drag(false),
            ..Config::default()
        };
        // 去掉调整大小的 Shift 后与移动相同：拒绝且不改动。
        assert_eq!(
            toggle_drag_mod(&mut c, DragKind::Resize, 2).map_err(|e| e.zh),
            Err("移动与调整大小的修饰键不能相同。")
        );
        assert_eq!(mods_text(c.mouse_drag.resize_mods), "ctrl+shift+cmd");
        assert_eq!(toggle_drag_mod(&mut c, DragKind::Move, 0), Ok(()));
        assert_eq!(mods_text(c.mouse_drag.move_mods), "cmd");
        assert_eq!(
            toggle_drag_mod(&mut c, DragKind::Move, 3).map_err(|e| e.zh),
            Err("至少选择一个修饰键。")
        );
        assert_eq!(mods_text(c.mouse_drag.move_mods), "cmd");
        assert_eq!(set_drag_enabled(&mut c, false), Ok(()));
        assert!(!c.mouse_drag.enabled);
    }

    #[test]
    fn drag_hint_texts() {
        use tabtile_core::drag::parse_mods;
        assert_eq!(
            drag_hint(parse_mods("shift").unwrap(), false, Lang::Zh),
            "只用 Shift 时，按住 Shift 移动鼠标就会拖动窗口。"
        );
        assert_eq!(
            drag_hint(parse_mods("cmd").unwrap(), true, Lang::Zh),
            "只用 Win 时，松开会弹出开始菜单。"
        );
        assert_eq!(
            drag_hint(parse_mods("ctrl+cmd").unwrap(), false, Lang::Zh),
            ""
        );
    }
    /// 可恢复的配置警告在英文界面的预览中保留字段路径和可确认的规范化配置。
    #[test]
    fn import_preview_in_english() {
        let p = import_preview(
            r#"{"language":"en","switcher":{"show_delay_ms":3000}}"#,
            false,
            tabtile_core::i18n::Lang::En,
        )
        .unwrap();
        assert!(p.lines.iter().all(|line| line.is_ascii()));
        assert!(
            p.lines
                .iter()
                .any(|line| line.starts_with("Layout shortcuts"))
        );
        assert!(
            p.warnings
                .iter()
                .any(|w| w.starts_with("Invalid switcher.show_delay_ms"))
        );
        assert!(
            p.warnings
                .iter()
                .all(|w| !w.chars().any(|c| ('一'..='龥').contains(&c)))
        );
        assert_eq!(p.config["switcher"]["show_delay_ms"], 0);
    }
}
