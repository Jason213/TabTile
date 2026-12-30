//! TabTile 设置程序：由常驻进程以 `--ipc <地址>` 启动，只做显示与文件对话框；修改以整份配置提交给常驻进程，
//! 界面以常驻进程回传的状态为准。不能单独启动；除重开流程外，常驻进程断开时窗口随之关闭。
#![cfg_attr(windows, windows_subsystem = "windows")]

mod conn;
mod layout_icons;
mod model;
#[cfg(target_os = "macos")]
mod reopen;
mod samples;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use slint::winit_030::{WinitWindowAccessor as _, winit};
use slint::{Model as _, ModelRc, VecModel};
use tabtile_core::action::{Action, Category};
use tabtile_core::app_info::{REPO_URL, releases_url};
use tabtile_core::binding::{BindingTarget, binding, set_binding_localized as set_binding};
use tabtile_core::config::{Config, Language, to_json_string};
use tabtile_core::custom::{CustomSize, TargetDisplay};
use tabtile_core::function_keys::{Output, ROW, Rule};
use tabtile_core::hyper::{HyperKey, HyperRelay, TapAction};
use tabtile_core::i18n::{self, Label, Lang};
use tabtile_core::layout::RepeatMode;
use tabtile_core::switcher::{AppScope, OverlayPosition};
use tabtile_ipc::{
    AppInfo, ClientMsg, LoginState, Permission, RecordOutcome, ServerMsg, SettingsPage,
    UpdateStatus,
};

use conn::Conn;
use model::{
    Axis, BindingRow, CustomForm, FieldText, Hello, ImportPreview, Model, Outbox as _, SetField,
    add_exception, add_ignored, binding_rows, custom_form, custom_rows, delete_custom,
    delete_exception, delete_ignored, delete_set, exception_mode, export_allowed, field_index,
    filter_rows, format_number, import_preview, layout_hint, on_hello, options, preview,
    set_browser_tabs, set_exception_hide, set_exception_mode, set_field, set_gap, set_group_by_app,
    set_show_delay, set_show_hints, size_hint, validate_custom,
};
use model::{
    HyperChange, convert_prompt, disable_hyper, enable_hyper, hyper_change, hyper_choice_label,
    hyper_choices, hyper_desc, hyper_status_reason, hyper_status_text, kept_notice,
    set_hyper_relay, set_hyper_tap,
};
use model::{RecordNote, Resolve, resolve_conflict};
use model::{
    add_hover_ignored, adjacent_rows, delete_hover_ignored, display_boxes, display_rows, drag_hint,
    hover_delay_index, hover_key_index, set_drag_enabled, set_hover_delay, set_hover_pause_key,
    set_hover_toggle, toggle_drag_mod,
};
use tabtile_core::drag::DragKind;

slint::include_modules!();

/// 界面线程上的状态。
struct App {
    model: Model,
    conn: Conn,
    ui: slint::Weak<AppWindow>,
    /// 首条消息决定握手结果，之后的推送不能改变它。
    hello: Option<Hello>,
    /// 重开时交给系统的应用包，点击后移交给后台线程。
    #[cfg(target_os = "macos")]
    bundle: Option<PathBuf>,
    /// 自定义尺寸编辑框正在编辑的下标；新增时为 `None`。
    editing: Option<usize>,
    /// 打开编辑框时设置窗口所在显示器的逻辑尺寸（示意预览用）；取不到时为 `None`。
    screen: Option<(f64, f64)>,
    /// 录到组合后新增的一套已保存：收到确认后切到这一套。
    select_new_set: bool,
    /// 本次会话里从运行中的应用或应用文件得到的名称（标识 → 名称）。
    names: HashMap<String, String>,
    /// 已请常驻程序在各屏显示编号角标（停在显示器页期间）。
    numbers_on: bool,
    /// 最近一次开始录制时所在的页；切页后据此判断进行中的录制是不是留在了离开的页面上。
    record_page: i32,
    /// 运行中的应用或应用文件识别结果要加到哪张表。
    pick_for: Table,
    /// 最近一次运行中的应用列表（应用列表对话框按下标选取）。
    apps: Vec<AppInfo>,
    /// 等待确认的导入。
    import: Option<(String, ImportPreview)>,
    /// 等待确认框回答的 Hyper Key 改动（`AskConvert` 或 `AskRevert`）；有值时确认框打开。
    hyper_ask: Option<HyperChange>,
    /// 最近的编辑框输入，语言变化时据此刷新即时解释。
    preview_form: CustomForm,
    /// 间隙与显示延迟输入框的回写状态（只在配置里的值变化时回写，不覆盖正在输入的文字）。
    gap_text: RefCell<FieldText>,
    /// 鼠标拖动修饰键被拒的说明（显示在该分组下方，下一次成功修改时清空）。
    drag_error: String,
    delay_text: RefCell<FieldText>,
}

/// 共用应用选择器的不同用途。
#[derive(Clone, Copy)]
enum Table {
    Exceptions,
    Ignored,
    HoverIgnored,
    FunctionKeys,
}

/// 界面传来的表编号：0 为切换例外，1 为布局忽略，2 为悬停聚焦忽略，3 为应用功能键。
fn table(t: i32) -> Table {
    match t {
        1 => Table::Ignored,
        2 => Table::HoverIgnored,
        3 => Table::FunctionKeys,
        _ => Table::Exceptions,
    }
}

/// 切换器每套的下拉项（界面里的编号即下标）与名称；样式用卡片显示，不在下拉行中。
const SET_FIELDS: [(SetField, Label); 10] = [
    (SetField::Apps, i18n::FIELD_APPS),
    (SetField::Screens, i18n::FIELD_SCREENS),
    (SetField::Desktops, i18n::FIELD_DESKTOPS),
    (SetField::Minimized, i18n::FIELD_MINIMIZED),
    (SetField::Hidden, i18n::FIELD_HIDDEN),
    (SetField::Fullscreen, i18n::FIELD_FULLSCREEN),
    (SetField::Windowless, i18n::FIELD_WINDOWLESS),
    (SetField::Order, i18n::FIELD_ORDER),
    (SetField::Style, i18n::FIELD_STYLE),
    (SetField::OnRelease, i18n::FIELD_RELEASE),
];

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// 在界面线程上使用 `App`（连接成功之后才存在）。
fn with_app(f: impl FnOnce(&mut App)) {
    APP.with_borrow_mut(|app| {
        if let Some(app) = app.as_mut() {
            f(app);
        }
    });
}

impl App {
    /// 为新连接初始化窗口模型，握手前已可按启动语言报告错误。
    fn new(ui: &AppWindow, conn: Conn, lang: Lang) -> Self {
        Self {
            model: Model {
                lang,
                ..Model::default()
            },
            conn,
            ui: ui.as_weak(),
            hello: None,
            #[cfg(target_os = "macos")]
            bundle: std::env::current_exe()
                .ok()
                .and_then(|exe| reopen::app_bundle(&exe).map(Path::to_owned)),
            editing: None,
            screen: None,
            select_new_set: false,
            names: HashMap::new(),
            numbers_on: false,
            record_page: -1,
            pick_for: Table::Exceptions,
            apps: Vec::new(),
            import: None,
            hyper_ask: None,
            preview_form: CustomForm::default(),
            gap_text: RefCell::default(),
            drag_error: String::new(),
            delay_text: RefCell::default(),
        }
    }

    /// 重开期间原连接必然断开，迟到的断连通知也不能清掉失败提示。
    fn on_close(&self) {
        if let Some(ui) = self.ui.upgrade()
            && !matches!(
                ui.get_reopen_state(),
                ReopenState::Reopening | ReopenState::Failed
            )
        {
            ui.invoke_quit();
        }
    }

    /// 只在版本不一致且位于应用包内时，交出一次重开所需的协议号和路径。
    #[cfg(target_os = "macos")]
    fn begin_reopen(&mut self) -> Option<(u32, PathBuf)> {
        let Some(Hello::Mismatch(Some(protocol))) = self.hello else {
            return None;
        };
        let ui = self.ui.upgrade()?;
        let bundle = self.bundle.take()?;
        ui.set_reopen_state(ReopenState::Reopening);
        ui.set_fatal(i18n::REOPENING.text(self.model.lang).into());
        Some((protocol, bundle))
    }

    /// 仅新端已确认打开设置时关闭旧窗口，失败则保留对应的手动恢复说明。
    #[cfg(target_os = "macos")]
    fn finish_reopen(&self, result: Result<(), reopen::Failure>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let label = match result {
            Ok(()) => return ui.invoke_quit(),
            Err(reopen::Failure::DidNotQuit) => i18n::REOPEN_QUIT_FAILED,
            Err(reopen::Failure::DidNotOpen) => i18n::REOPEN_LAUNCH_FAILED,
        };
        ui.set_reopen_state(ReopenState::Failed);
        ui.set_fatal(label.text(self.model.lang).into());
    }

    /// 处理常驻进程的一条消息。
    fn on_msg(&mut self, msg: ServerMsg) {
        let Some(ui) = self.ui.upgrade() else { return };
        match self.hello {
            None => {
                let h = on_hello(&msg);
                self.hello = Some(h);
                match h {
                    // 握手前可能已点进显示器页。
                    Hello::Ok => self.sync_page(),
                    #[cfg(target_os = "macos")]
                    Hello::Mismatch(Some(_)) if self.bundle.is_some() => {
                        ui.set_reopen_state(ReopenState::Available);
                        ui.set_fatal(i18n::REOPEN_PROMPT.text(self.model.lang).into());
                    }
                    Hello::Mismatch(_) => {
                        ui.set_fatal(i18n::VERSION_MISMATCH.text(self.model.lang).into())
                    }
                }
                return;
            }
            Some(Hello::Mismatch(_)) => return,
            Some(Hello::Ok) => {}
        }
        match msg {
            ServerMsg::State { ack, state } => {
                let lang = state.lang;
                let changed = lang != self.model.lang;
                self.model.on_state(ack, *state);
                if changed {
                    select_language(lang).expect("设置程序内置中英文翻译");
                    show_sample_texts(&ui, lang);
                    if ui.get_custom_dialog() {
                        self.update_preview(&ui, &self.preview_form);
                    }
                    if let Some((text, p)) = &mut self.import {
                        *p = import_preview(text, cfg!(windows), lang).expect("已解析的导入预览");
                        show_import(&ui, p);
                    }
                }
                if self.select_new_set && !self.model.waiting {
                    self.select_new_set = false;
                    let last = self.model.cfg.switcher.sets.len().saturating_sub(1);
                    ui.set_switcher_current(i32::try_from(last).unwrap_or(0));
                }
            }
            ServerMsg::Error { message } => self.model.on_error(message),
            ServerMsg::Recorded { outcome } => {
                self.select_new_set = self.model.recording == Some(BindingTarget::NewSwitcherSet)
                    && matches!(outcome, RecordOutcome::Saved { .. });
                #[cfg(target_os = "macos")]
                self.finish_function(&ui, &outcome);
                self.model.on_recorded(&outcome);
            }
            ServerMsg::Raise { page } => {
                if let Some(page) = page {
                    ui.set_page(match page {
                        SettingsPage::About => 2,
                        SettingsPage::Welcome => 9,
                    });
                }
                raise(&ui);
            }
            ServerMsg::Apps { apps } => {
                for a in &apps {
                    self.names.insert(a.id.clone(), a.name.clone());
                }
                let rows: Vec<AppRow> = apps
                    .iter()
                    .map(|a| AppRow {
                        name: a.name.clone().into(),
                        id: a.id.clone().into(),
                        mode: 0,
                        hide: false,
                    })
                    .collect();
                ui.set_picker_apps(ModelRc::new(VecModel::from(rows)));
                ui.set_picker_loading(false);
                self.apps = apps;
            }
            ServerMsg::AppFound { app } => match app {
                None => self
                    .model
                    .on_error(i18n::APP_UNKNOWN.text(self.model.lang).into()),
                Some(info) => {
                    self.names.insert(info.id.clone(), info.name);
                    self.add_app(&info.id);
                }
            },
            ServerMsg::Hello { .. } | ServerMsg::Opened => {}
        }
        self.refresh(&ui);
    }

    /// 在本地副本上修改并提交；失败时把原因显示在状态栏并恢复界面。
    fn edit(&mut self, f: impl FnOnce(&mut Config) -> Result<(), Label>) {
        if let Err(e) = self.model.edit(&self.conn, f) {
            self.model.on_error(e.into());
            // 输入被拒：把输入框恢复成配置里的值。
            self.gap_text.borrow_mut().reset();
            self.delay_text.borrow_mut().reset();
        }
        if let Some(ui) = self.ui.upgrade() {
            self.refresh(&ui);
        }
    }

    /// 点了录制框下方的“交换”或“用到这里”：两处改动一次提交；用到新的一套时，随后切到这一套。
    fn resolve_conflict(&mut self, how: Resolve) {
        let Some(RecordNote {
            target,
            shortcut: Some(sc),
            ..
        }) = self.model.record_note
        else {
            return;
        };
        let seq = self.model.seq;
        self.edit(move |c| resolve_conflict(c, target, sc, how));
        if target == BindingTarget::NewSwitcherSet && self.model.seq != seq {
            self.select_new_set = true;
        }
    }

    /// 在 Hyper Key 下拉里改选了第 `i` 项：直接保存，或先打开转换 / 换回确认框。
    fn select_hyper(&mut self, i: i32) {
        let choices = hyper_choices(cfg!(windows));
        let Some(&key) = usize::try_from(i).ok().and_then(|i| choices.get(i)) else {
            return;
        };
        match hyper_change(&self.model.cfg, key) {
            HyperChange::Set(Some(k)) => self.edit(move |c| enable_hyper(c, k, None)),
            HyperChange::Set(None) => self.edit(|c| disable_hyper(c, false)),
            ask => {
                self.hyper_ask = Some(ask);
                if let Some(ui) = self.ui.upgrade() {
                    self.refresh(&ui);
                }
            }
        }
    }

    /// 回答 Hyper Key 确认框：`yes` 为第一个按钮（全部转换 / 换回）。两种回答都保存所选的键；转换成功后
    /// 把因撞车保留原样的几项放进状态栏提示。
    fn answer_hyper(&mut self, yes: bool) {
        match self.hyper_ask.take() {
            Some(HyperChange::AskConvert { key, plan }) => {
                let notice = yes
                    .then(|| kept_notice(&plan, &self.model.cfg, self.model.lang))
                    .flatten();
                let seq = self.model.seq;
                self.edit(move |c| enable_hyper(c, key, yes.then_some(&plan)));
                // 提交成功时序号前进（同时清空了状态栏提示），这时再放上保留项的提示；失败时保留失败原因。
                if self.model.seq != seq && notice.is_some() {
                    self.model.notice = notice;
                    if let Some(ui) = self.ui.upgrade() {
                        self.refresh(&ui);
                    }
                }
            }
            Some(HyperChange::AskRevert) => self.edit(move |c| disable_hyper(c, yes)),
            Some(HyperChange::Set(_)) | None => {}
        }
    }

    /// 在 Hyper Key 确认框里按了 Esc：取消这次改选，配置不变，下拉回到原来的键。
    fn dismiss_hyper(&mut self) {
        self.hyper_ask = None;
        if let Some(ui) = self.ui.upgrade() {
            self.refresh(&ui);
        }
    }

    /// 把应用加到 `pick_for` 指定的表；已在表中时在状态栏说明。
    fn add_app(&mut self, id: &str) {
        let id = id.to_owned();
        let table = self.pick_for;
        if matches!(table, Table::FunctionKeys) {
            if let Some(ui) = self.ui.upgrade() {
                ui.set_function_app(id.clone().into());
                ui.set_function_name(self.app_name(&id).into());
            }
            return;
        }
        self.edit(move |c| {
            let added = match table {
                Table::Exceptions => add_exception(c, &id),
                Table::Ignored => add_ignored(c, &id),
                Table::HoverIgnored => add_hover_ignored(c, &id),
                Table::FunctionKeys => unreachable!(),
            };
            if added { Ok(()) } else { Err(i18n::APP_LISTED) }
        });
    }

    /// 应用的显示名：常驻进程提供的名称，其次是本次会话里得到的名称；都没有时为空（界面只显示标识）。
    fn app_name(&self, id: &str) -> String {
        self.model
            .state
            .as_ref()
            .and_then(|s| s.app_names.get(id))
            .or_else(|| self.names.get(id))
            .cloned()
            .unwrap_or_default()
    }

    /// 切换器页当前显示的套。
    fn current_set(&self) -> usize {
        self.ui
            .upgrade()
            .and_then(|ui| usize::try_from(ui.get_switcher_current()).ok())
            .unwrap_or(0)
    }

    /// 为 `target` 开始录制，记下开始录制时所在的页。
    fn record(&mut self, target: BindingTarget) {
        self.record_page = self.ui.upgrade().map_or(-1, |ui| ui.get_page());
        self.model.record(&self.conn, target);
        if let Some(ui) = self.ui.upgrade() {
            self.refresh(&ui);
        }
    }

    #[cfg(target_os = "macos")]
    fn record_function(&mut self, field: i32) {
        let Some(ui) = self.ui.upgrade() else { return };
        if field == 0 {
            self.cancel_function();
        } else if matches!(field, 1 | 2) && ui.get_page() == 10 && !self.model.waiting {
            self.model.notice = None;
            ui.set_function_recording(field);
            self.model
                .request(&self.conn, |seq| ClientMsg::RecordFunction { seq });
            self.refresh(&ui);
        }
    }

    #[cfg(target_os = "macos")]
    fn cancel_function(&self) {
        if let Some(ui) = self.ui.upgrade()
            && ui.get_function_recording() != 0
        {
            ui.set_function_recording(0);
            self.conn.send(&ClientMsg::CancelRecord);
        }
    }

    /// 录入只改表单。失焦、切页或取消后，不再接受已经在途的结果。
    #[cfg(target_os = "macos")]
    fn finish_function(&mut self, ui: &AppWindow, outcome: &RecordOutcome) {
        let field = ui.get_function_recording();
        ui.set_function_recording(0);
        if field == 0 || ui.get_page() != 10 {
            return;
        }
        match outcome {
            RecordOutcome::Captured { shortcut } if field == 2 => {
                ui.invoke_fill_function_output(shortcut.as_str().into());
            }
            RecordOutcome::Captured { shortcut } => {
                let parsed = shortcut
                    .parse::<tabtile_core::shortcut::Shortcut>()
                    .ok()
                    .and_then(|sc| Some((sc, function_index(sc.key)?)));
                let Some((sc, index)) = parsed else {
                    self.model.on_error(
                        Label {
                            zh: "触发键请选择 F1–F12，可同时按住修饰键。",
                            en: "Choose F1–F12 with optional modifiers for the input.",
                        }
                        .text(self.model.lang)
                        .into(),
                    );
                    return;
                };
                ui.set_function_key_index(index);
                ui.set_function_ctrl(sc.mods.ctrl);
                ui.set_function_alt(sc.mods.alt);
                ui.set_function_shift(sc.mods.shift);
                ui.set_function_cmd(sc.mods.cmd);
            }
            RecordOutcome::Rejected { reason, .. } => self.model.on_error(reason.clone()),
            _ => {}
        }
    }

    /// 页面切换后（推迟到下一轮事件循环执行）：进行中的录制是在别的页开始的，就取消它——录制框在离开的页面上，
    /// 用户已看不到录制提示，下一次组合键不能悄悄写进那一页的设置；在当前页刚开始的录制（切页后、本回调执行前）
    /// 保留。再按当前页同步各屏编号角标。
    fn page_changed(&mut self) {
        let page = self.ui.upgrade().map_or(-1, |ui| ui.get_page());
        #[cfg(target_os = "macos")]
        if page != 10 {
            self.cancel_function();
        } else if let Some(ui) = self.ui.upgrade() {
            self.refresh_function_rows(&ui);
            self.request_function_state();
        }
        if self.model.recording.is_some() && page != self.record_page {
            self.conn.send(&ClientMsg::CancelRecord);
        }
        self.sync_page();
    }

    /// 目标应用激活后才知道映射结果。打开此页或切回窗口时刷新，避免常驻轮询。
    #[cfg(target_os = "macos")]
    fn request_function_state(&self) {
        if self.hello == Some(Hello::Ok) && self.ui.upgrade().is_some_and(|ui| ui.get_page() == 10)
        {
            self.conn.send(&ClientMsg::GetState);
        }
    }

    /// 按当前页同步各屏编号角标：停在显示器页（第 5 页）且版本握手已完成时请常驻程序显示编号，并立即取一次状态
    /// （示意图不必等下一秒的轮询）；否则隐藏。状态没变不重复发送。切页回调推迟执行、握手可能晚于选页，
    /// 所以一律以执行这一刻的页面为准，不用回调捕获的页号。
    fn sync_page(&mut self) {
        let page = self.ui.upgrade().map_or(-1, |ui| ui.get_page());
        let want = page == 5 && self.hello == Some(Hello::Ok);
        if want != self.numbers_on {
            self.conn.send(&ClientMsg::ShowDisplayNumbers { on: want });
            if want {
                self.conn.send(&ClientMsg::GetState);
            }
            self.numbers_on = want;
        }
    }

    /// 显示器页“移到相邻显示器”组第 `i` 行对应的目标，与生成这些行的 `adjacent_rows` 同一来源；越界为 `None`。
    fn adjacent_target(&self, i: i32) -> Option<BindingTarget> {
        adjacent_rows(
            &self.model.cfg,
            &[],
            cfg!(target_os = "macos"),
            self.model.lang,
        )
        .get(usize::try_from(i).ok()?)
        .map(|r| r.target)
    }

    /// 布局快捷键页当前显示的第 `i` 行对应的目标。
    fn shown_binding(&self, i: i32) -> Option<BindingTarget> {
        let ui = self.ui.upgrade()?;
        let rows = filter_rows(
            &binding_rows(
                &self.model.cfg,
                &[],
                cfg!(target_os = "macos"),
                self.model.lang,
            ),
            &ui.get_bindings_query(),
        );
        rows.get(usize::try_from(i).ok()?).map(|r| r.target)
    }

    /// 打开自定义尺寸编辑框：`i` 为要编辑的下标，`None` 为新增。
    fn open_custom(&mut self, i: Option<usize>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let form = match i {
            Some(i) => match self.model.cfg.custom_sizes.get(i) {
                Some(c) => custom_form(c),
                None => return,
            },
            None => CustomForm {
                x: "0".into(),
                y: "0".into(),
                index: "1".into(),
                ..CustomForm::default()
            },
        };
        self.editing = i;
        self.screen = ui
            .window()
            .with_winit_window(|w| {
                let m = w.current_monitor()?;
                let (size, f) = (m.size(), m.scale_factor());
                (size.width > 0 && size.height > 0 && f > 0.0)
                    .then(|| (f64::from(size.width) / f, f64::from(size.height) / f))
            })
            .flatten();
        self.preview_form = form.clone();
        self.update_preview(&ui, &form);
        ui.set_custom_form(CustomFormData {
            name: form.name.into(),
            width: form.width.into(),
            height: form.height.into(),
            position: i32::try_from(form.position).unwrap_or(0),
            x: form.x.into(),
            y: form.y.into(),
            display: i32::try_from(form.display).unwrap_or(0),
            index: form.index.into(),
        });
        ui.set_custom_adding(i.is_none());
        ui.set_custom_error("".into());
        ui.set_custom_dialog(true);
    }

    /// 编辑框的即时解释与示意预览；示意屏幕取不到尺寸时按 1440×900 画并注明。
    fn update_preview(&self, ui: &AppWindow, form: &CustomForm) {
        let lang = self.model.lang;
        let mac = cfg!(target_os = "macos");
        let (text, err) = size_hint(&form.width, Axis::Width, mac, lang);
        ui.set_custom_width_hint(text.into());
        ui.set_custom_width_hint_error(err);
        let (text, err) = size_hint(&form.height, Axis::Height, mac, lang);
        ui.set_custom_height_hint(text.into());
        ui.set_custom_height_hint_error(err);
        ui.set_custom_layout_hint(layout_hint(form, lang).into());
        let screen = self.screen.unwrap_or((1440.0, 900.0));
        ui.set_custom_screen_ratio((screen.0 / screen.1) as f32);
        match preview(form, screen) {
            Some(p) => {
                ui.set_custom_preview_x(p.x as f32);
                ui.set_custom_preview_y(p.y as f32);
                ui.set_custom_preview_w(p.w as f32);
                ui.set_custom_preview_h(p.h as f32);
                ui.set_custom_keep_w(p.keep_w);
                ui.set_custom_keep_h(p.keep_h);
                ui.set_custom_preview_shown(true);
            }
            None => ui.set_custom_preview_shown(false),
        }
        let target = match form.display {
            1 => Some(i18n::NEXT_SCREEN.text(lang).to_owned()),
            2 => Some(i18n::PREVIOUS_SCREEN.text(lang).to_owned()),
            3 => Some(match form.index.trim().parse::<usize>() {
                Ok(n) if n >= 1 => lang.display_number(n),
                _ => i18n::SPECIFIC_SCREEN.text(lang).to_owned(),
            }),
            _ => None,
        };
        let mut notes: Vec<String> = target.map(|t| lang.appears_on(&t)).into_iter().collect();
        if self.screen.is_none() {
            notes.push(i18n::ESTIMATED_PREVIEW.text(lang).to_owned());
        }
        ui.set_custom_preview_note(notes.join("\n").into());
    }

    /// 保存编辑框：校验不通过时在框内显示原因，通过则关闭并提交。编辑时保留原快捷键。
    fn save_custom(&mut self, f: &CustomFormData) {
        let Some(ui) = self.ui.upgrade() else { return };
        let form = form_of(f);
        let editing = self.editing;
        let keep = editing
            .and_then(|i| self.model.cfg.custom_sizes.get(i))
            .and_then(|c| c.shortcut);
        match validate_custom(&form, keep) {
            Err(e) => ui.set_custom_error(e.text(self.model.lang).into()),
            Ok(size) => {
                ui.set_custom_dialog(false);
                self.edit(move |c| {
                    match editing {
                        Some(i) => *c.custom_sizes.get_mut(i).ok_or(i18n::NO_TARGET)? = size,
                        None => c.custom_sizes.push(size),
                    }
                    Ok(())
                });
            }
        }
    }

    /// 把模型写到界面。
    fn refresh(&self, ui: &AppWindow) {
        let m = &self.model;
        let mac = cfg!(target_os = "macos");
        ui.set_ready(m.state.is_some());
        ui.set_waiting(m.waiting);
        ui.set_status(
            m.notice
                .clone()
                .unwrap_or_else(|| i18n::APPLIED_IMMEDIATELY.text(m.lang).into())
                .into(),
        );
        ui.set_status_error(m.notice.is_some());
        let Some(state) = &m.state else { return };
        // 配置文件无法读取的说明优先显示：它决定当前看到的是不是用户自己的设置。
        let (banner, permissions) = if let Some(notice) = &state.config_notice {
            (notice.as_str(), false)
        } else if state.paused {
            (i18n::PAUSED_BANNER.text(m.lang), false)
        } else if state.accessibility == Some(false) {
            (i18n::AX_BANNER.text(m.lang), true)
        } else {
            ("", false)
        };
        ui.set_banner(banner.into());
        ui.set_banner_permissions(permissions);
        ui.set_login_on(matches!(
            state.login_item,
            LoginState::On | LoginState::NeedsApproval
        ));
        ui.set_login_note(
            match &state.login_item {
                LoginState::NeedsApproval => i18n::LOGIN_APPROVAL.text(m.lang).into(),
                LoginState::Error { message } => message.clone(),
                LoginState::On | LoginState::Off => String::new(),
            }
            .into(),
        );
        ui.set_language(language_index(m.cfg.language));
        ui.set_menu_icon(m.cfg.menu_icon);
        ui.set_repeat_mode(match m.cfg.layout.repeat_mode {
            RepeatMode::None => 0,
            RepeatMode::CycleSize => 1,
            RepeatMode::AcrossDisplays => 2,
        });
        if let Some(t) = self
            .gap_text
            .borrow_mut()
            .update(format_number(m.cfg.layout.gap))
        {
            ui.set_gap_text(t.into());
        }
        ui.set_gap_outer(m.cfg.layout.gap_outer);
        let drag = m.cfg.mouse_drag;
        let flags = |m: tabtile_core::shortcut::Mods| {
            slint::ModelRc::new(slint::VecModel::from(vec![m.ctrl, m.alt, m.shift, m.cmd]))
        };
        let windows = cfg!(windows);
        ui.set_drag_enabled(drag.enabled);
        ui.set_drag_move(flags(drag.move_mods));
        ui.set_drag_resize(flags(drag.resize_mods));
        ui.set_drag_move_hint(drag_hint(drag.move_mods, windows, m.lang).into());
        ui.set_drag_resize_hint(drag_hint(drag.resize_mods, windows, m.lang).into());
        ui.set_drag_error(self.drag_error.as_str().into());
        let hover = &m.cfg.hover_focus;
        ui.set_hover_enabled(hover.enabled);
        ui.set_hover_stop(hover.require_stop);
        ui.set_hover_multi(hover.require_multiple_displays);
        ui.set_hover_change(hover.require_display_change);
        ui.set_hover_space(hover.ignore_space_change);
        ui.set_hover_delay(i32::try_from(hover_delay_index(hover.delay_ms)).unwrap_or(0));
        ui.set_hover_key(i32::try_from(hover_key_index(hover.pause_key)).unwrap_or(0));
        let granted = |v: Option<bool>| {
            if v == Some(true) {
                i18n::GRANTED.text(m.lang)
            } else {
                i18n::NOT_GRANTED.text(m.lang)
            }
        };
        ui.set_accessibility_granted(state.accessibility == Some(true));
        ui.set_accessibility_status(granted(state.accessibility).into());
        ui.set_capture_status(granted(state.screen_capture).into());
        ui.set_capture_granted(state.screen_capture == Some(true));
        ui.set_paused(state.paused);
        // 布局快捷键页的 38 个动作（显示器类在显示器页）。
        let bound = Action::ALL
            .iter()
            .filter(|a| a.category() != Category::Displays)
            .filter(|a| m.cfg.bindings.get(a).is_some_and(Option::is_some))
            .count();
        ui.set_layout_bound(i32::try_from(bound).unwrap_or(0));
        ui.set_version(state.version.clone().into());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let update_on = m.cfg.update_check;
        ui.set_update_check(update_on);
        ui.set_update_in_app(state.update.in_app);
        ui.set_update_status(update_status_text(m.lang, update_on, &state.update, now).into());
        let page = state.update.available.as_ref().filter(|_| update_on);
        ui.set_update_page(page.map_or_else(String::new, |a| a.page.clone()).into());
        ui.set_mac(mac);
        self.refresh_hyper(ui, state.hyper, windows);
        let conflicts = m.conflicts();
        let rows = filter_rows(
            &binding_rows(&m.cfg, conflicts, mac, m.lang),
            &ui.get_bindings_query(),
        );
        // 布局动作的类别按 Action::ALL 的顺序排列，同类相邻，相邻去重即为类别列表。
        let mut categories: Vec<String> = Vec::new();
        let mut counts: Vec<i32> = Vec::new();
        for a in Action::ALL
            .iter()
            .filter(|a| a.category() != Category::Displays)
        {
            let c = a.category().label(m.lang);
            if categories.last().is_none_or(|last| last != c) {
                categories.push(c.to_owned());
                counts.push(0);
            }
            if let Some(n) = counts.last_mut() {
                *n += 1;
            }
        }
        ui.set_binding_category_counts(ModelRc::new(VecModel::from(counts)));
        ui.set_binding_rows(ui_rows(&rows, m, &categories, |_| String::new()));
        ui.set_binding_categories(ModelRc::new(VecModel::from(
            categories
                .iter()
                .map(slint::SharedString::from)
                .collect::<Vec<_>>(),
        )));
        let customs = custom_rows(&m.cfg, conflicts, mac, m.lang);
        ui.set_custom_rows(ui_rows(&customs, m, &[], |i| {
            m.cfg
                .custom_sizes
                .get(i)
                .map(|c| custom_summary(c, m.lang))
                .unwrap_or_default()
        }));
        // 快速导航：各行名称，与同样行数的位置数组（页面布局后填写各行纵坐标）。行数不变时保留已测得的位置：
        // 换成全 0 的新数组会让索引在各行重新测量之前把它们都当成在顶端，高亮丢失、索引列跳动。
        ui.set_custom_titles(ModelRc::new(VecModel::from(
            customs
                .iter()
                .map(|r| slint::SharedString::from(r.label.as_str()))
                .collect::<Vec<_>>(),
        )));
        if ui.get_custom_offsets().row_count() != customs.len() {
            ui.set_custom_offsets(ModelRc::new(VecModel::from(vec![0.0f32; customs.len()])));
        }
        // 显示器页：示意图按常驻程序给的顺序编号，行数取已连接块数与已配置的最大序号中的较大者。
        let displays = &state.displays[..];
        let boxes = display_boxes(displays);
        let adjacent = adjacent_rows(&m.cfg, conflicts, mac, m.lang);
        let recorded = m.cfg.display_shortcuts.iter().flatten().count()
            + adjacent
                .iter()
                .filter(|r| binding(&m.cfg, r.target).is_some())
                .count();
        ui.set_display_count(i32::try_from(recorded).unwrap_or(0));
        ui.set_display_extent_w(boxes.iter().map(|b| b.x + b.w).fold(0.0, f32::max));
        ui.set_display_extent_h(boxes.iter().map(|b| b.y + b.h).fold(0.0, f32::max));
        ui.set_display_boxes(ModelRc::new(VecModel::from(
            boxes
                .iter()
                .map(|b| DisplayBox {
                    x: b.x,
                    y: b.y,
                    w: b.w,
                    h: b.h,
                    number: i32::try_from(b.number).unwrap_or(0),
                    primary: b.primary,
                })
                .collect::<Vec<_>>(),
        )));
        let adjacent: Vec<DisplayRow> = adjacent.iter().map(|r| display_row(m, r, true)).collect();
        if let Some(model) = sync_rows(&ui.get_display_adjacent_rows(), adjacent) {
            ui.set_display_adjacent_rows(model);
        }
        let rows: Vec<DisplayRow> =
            display_rows(&m.cfg, conflicts, displays.len(), m.recording, mac, m.lang)
                .iter()
                .map(|d| display_row(m, &d.row, d.connected))
                .collect();
        if let Some(model) = sync_rows(&ui.get_display_rows(), rows) {
            ui.set_display_rows(model);
        }
        self.refresh_switcher(ui, mac);
        if mac {
            ui.set_function_count(m.cfg.function_keys.len() as i32);
            #[cfg(target_os = "macos")]
            ui.set_function_notice(
                state
                    .function_key_notice
                    .as_deref()
                    .unwrap_or_default()
                    .into(),
            );
            if ui.get_page() == 10 {
                self.refresh_function_rows(ui);
            }
        }
        let exceptions: Vec<AppRow> = m
            .cfg
            .exceptions
            .iter()
            .map(|e| AppRow {
                name: self.app_name(&e.app).into(),
                id: e.app.clone().into(),
                mode: i32::try_from(exception_mode(e)).unwrap_or(0),
                hide: e.hide,
            })
            .collect();
        ui.set_exception_rows(ModelRc::new(VecModel::from(exceptions)));
        let ignored: Vec<AppRow> = m
            .cfg
            .ignored_apps
            .iter()
            .map(|id| AppRow {
                name: self.app_name(id).into(),
                id: id.clone().into(),
                mode: 0,
                hide: false,
            })
            .collect();
        ui.set_ignored_rows(ModelRc::new(VecModel::from(ignored)));
        let hover_ignored: Vec<AppRow> = m
            .cfg
            .hover_focus
            .ignored_apps
            .iter()
            .map(|id| AppRow {
                name: self.app_name(id).into(),
                id: id.clone().into(),
                mode: 0,
                hide: false,
            })
            .collect();
        ui.set_hover_ignored_rows(ModelRc::new(VecModel::from(hover_ignored)));
        ui.set_config_path(state.config_path.clone().into());
    }

    fn refresh_function_rows(&self, ui: &AppWindow) {
        let rules: Vec<FunctionRow> = self
            .model
            .cfg
            .function_keys
            .iter()
            .map(|rule| function_row(rule, self.app_name(&rule.app)))
            .collect();
        if let Some(model) = sync_rows(&ui.get_function_rows(), rules) {
            ui.set_function_rows(model);
        }
    }

    /// 布局快捷键页顶部的 Hyper Key 设置组与确认框。确认框打开期间下拉显示正在询问的选择，不被刷新弹回原值。
    fn refresh_hyper(
        &self,
        ui: &AppWindow,
        status: tabtile_core::hyper::HyperStatus,
        windows: bool,
    ) {
        let m = &self.model;
        let texts = |labels: Vec<Label>| {
            labels
                .iter()
                .map(|l| slint::SharedString::from(l.text(m.lang)))
                .collect::<Vec<_>>()
        };
        let choices = hyper_choices(windows);
        let labels = choices
            .iter()
            .map(|&k| hyper_choice_label(k, windows))
            .collect();
        if let Some(model) = sync_rows(&ui.get_hyper_choices(), texts(labels)) {
            ui.set_hyper_choices(model);
        }
        let shown = match &self.hyper_ask {
            Some(HyperChange::AskConvert { key, .. }) => Some(*key),
            Some(HyperChange::AskRevert) => None,
            Some(HyperChange::Set(_)) | None => m.cfg.hyper.key,
        };
        let index = choices.iter().position(|&k| k == shown).unwrap_or(0);
        ui.set_hyper_index(i32::try_from(index).unwrap_or(0));
        let (badge, ok) = hyper_status_text(status, m.lang);
        ui.set_hyper(HyperRow {
            label: i18n::HYPER_KEY.text(m.lang).into(),
            desc: hyper_desc(m.cfg.hyper.key, windows, m.lang).into(),
            show_status: m.cfg.hyper.key.is_some(),
            status_label: i18n::HYPER_STATUS.text(m.lang).into(),
            status: badge.into(),
            ok,
            reason: hyper_status_reason(status, m.lang).into(),
            show_tap: m.cfg.hyper.key == Some(HyperKey::CapsLock),
            tap_label: i18n::HYPER_TAP.text(m.lang).into(),
            show_relay: !windows && m.cfg.hyper.key.is_some(),
            relay_label: i18n::HYPER_RELAY.text(m.lang).into(),
            relay_note: i18n::HYPER_RELAY_NOTE.text(m.lang).into(),
        });
        let relays = HyperRelay::ALL.map(|r| r.label().into()).to_vec();
        if let Some(model) = sync_rows(&ui.get_hyper_relay_choices(), relays) {
            ui.set_hyper_relay_choices(model);
        }
        let relay = HyperRelay::ALL.iter().position(|&r| r == m.cfg.hyper.relay);
        ui.set_hyper_relay_index(relay.map_or(0, |i| i32::try_from(i).unwrap_or(0)));
        let taps = texts(vec![i18n::HYPER_TAP_CAPS, i18n::HYPER_TAP_NOTHING]);
        if let Some(model) = sync_rows(&ui.get_hyper_tap_choices(), taps) {
            ui.set_hyper_tap_choices(model);
        }
        ui.set_hyper_tap_index(i32::from(m.cfg.hyper.tap == TapAction::Nothing));
        ui.set_hyper_dialog_open(self.hyper_ask.is_some());
        if let Some(ask) = &self.hyper_ask {
            let (text, confirm, cancel) = match ask {
                HyperChange::AskConvert { plan, .. } => (
                    convert_prompt(plan, &m.cfg, !windows, m.lang),
                    i18n::HYPER_CONVERT_ALL,
                    i18n::HYPER_CONVERT_SKIP,
                ),
                HyperChange::AskRevert | HyperChange::Set(_) => (
                    i18n::HYPER_REVERT_PROMPT.text(m.lang).to_owned(),
                    i18n::HYPER_REVERT,
                    i18n::HYPER_KEEP,
                ),
            };
            ui.set_hyper_dialog(HyperDialogData {
                title: i18n::HYPER_KEY.text(m.lang).into(),
                text: text.into(),
                confirm: confirm.text(m.lang).into(),
                cancel: cancel.text(m.lang).into(),
            });
        }
    }

    /// 切换器页：标签、当前套的组合键与各项、全局设置。当前套超出范围（删除后）时退到最后一套。
    fn refresh_switcher(&self, ui: &AppWindow, mac: bool) {
        let m = &self.model;
        let sets = &m.cfg.switcher.sets;
        let tabs: Vec<SetTabData> = sets
            .iter()
            .enumerate()
            .map(|(i, s)| SetTabData {
                title: m.lang.set_name(i + 1).into(),
                key: s.shortcut.label(mac).into(),
                keys: keycaps_model(&s.shortcut.keycaps(mac)),
            })
            .collect();
        ui.set_switcher_tabs(ModelRc::new(VecModel::from(tabs)));
        let cur = self.current_set().min(sets.len().saturating_sub(1));
        ui.set_switcher_current(i32::try_from(cur).unwrap_or(0));
        let target = BindingTarget::SwitcherSet(cur);
        let conflict = m
            .conflicts()
            .iter()
            .find(|c| c.target == target)
            .map(|c| c.reason.clone())
            .unwrap_or_default();
        ui.set_switcher_note(field_note(m, target, conflict));
        ui.set_switcher_add_note(field_note(m, BindingTarget::NewSwitcherSet, String::new()));
        ui.set_switcher_recording(m.recording == Some(target));
        ui.set_switcher_adding(m.recording == Some(BindingTarget::NewSwitcherSet));
        if let Some(set) = sets.get(cur) {
            ui.set_switcher_key(set.shortcut.label(mac).into());
            ui.set_switcher_keys(keycaps_model(&set.shortcut.keycaps(mac)));
            ui.set_switcher_hints(set.show_hints);
            ui.set_switcher_group(set.group_by_app);
            ui.set_switcher_browser_tabs(set.browser_tabs);
            ui.set_switcher_apps_current(set.apps == AppScope::Current);
        }
        let index = |f| i32::try_from(field_index(&m.cfg, cur, f)).unwrap_or(0);
        ui.set_switcher_style(index(SetField::Style));
        let fields: Vec<FieldRow> = SET_FIELDS
            .iter()
            .enumerate()
            .filter(|(_, (f, _))| {
                *f != SetField::Style
                    && (mac || !matches!(f, SetField::Hidden | SetField::Windowless))
            })
            .map(|(id, (f, label))| FieldRow {
                label: label.text(m.lang).into(),
                field: i32::try_from(id).unwrap_or(0),
                options: ModelRc::new(VecModel::from(
                    options(*f)
                        .iter()
                        .map(|o| slint::SharedString::from(o.text(m.lang)))
                        .collect::<Vec<_>>(),
                )),
                index: index(*f),
            })
            .collect();
        if let Some(model) = sync_rows(&ui.get_switcher_fields(), fields) {
            ui.set_switcher_fields(model);
        }
        ui.set_switcher_position(match m.cfg.switcher.position {
            OverlayPosition::MouseScreen => 0,
            OverlayPosition::FocusedWindowScreen => 1,
            OverlayPosition::PrimaryScreen => 2,
        });
        if let Some(t) = self
            .delay_text
            .borrow_mut()
            .update(m.cfg.switcher.show_delay_ms.to_string())
        {
            ui.set_switcher_delay_text(t.into());
        }
    }
}

/// 录制框下方的提示转成界面数据，见 `Model::note`。
fn field_note(m: &Model, target: BindingTarget, conflict: String) -> FieldNote {
    let n = m.note(target, conflict, !cfg!(windows));
    FieldNote {
        text: n.text.into(),
        can_swap: n.can_swap,
        can_take: n.can_take,
    }
}

/// 文件对话框的初始目录：用户主目录（Windows 上常驻进程的工作目录可能是 System32）。
fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// 选择应用程序：macOS 选 `.app`（从“应用程序”文件夹开始），Windows 选 `.exe`（从 Program Files 开始）。
fn pick_app_file(lang: Lang) -> Option<PathBuf> {
    let (ext, start) = if cfg!(windows) {
        ("exe", std::env::var_os("ProgramFiles").map(PathBuf::from))
    } else {
        ("app", Some(PathBuf::from("/Applications")))
    };
    let mut dialog = rfd::FileDialog::new().add_filter(i18n::APPLICATIONS.text(lang), &[ext]);
    if let Some(dir) = start {
        dialog = dialog.set_directory(dir);
    }
    dialog.pick_file()
}

/// 编辑框界面数据转成模型的表单。
fn form_of(f: &CustomFormData) -> CustomForm {
    CustomForm {
        name: f.name.to_string(),
        width: f.width.to_string(),
        height: f.height.to_string(),
        position: usize::try_from(f.position).unwrap_or(0),
        x: f.x.to_string(),
        y: f.y.to_string(),
        display: usize::try_from(f.display).unwrap_or(0),
        index: f.index.to_string(),
    }
}

/// 键帽文字转成界面模型。
fn keycaps_model(keys: &[String]) -> ModelRc<slint::SharedString> {
    ModelRc::new(VecModel::from(
        keys.iter()
            .map(slint::SharedString::from)
            .collect::<Vec<_>>(),
    ))
}

/// 显示器页的一行：录制未保存的原因优先于未生效原因显示；`connected` 为假时界面标“未连接”。
fn display_row(m: &Model, r: &BindingRow, connected: bool) -> DisplayRow {
    DisplayRow {
        label: r.label.clone().into(),
        key: r.key.clone().into(),
        keys: keycaps_model(&r.keys),
        bound: binding(&m.cfg, r.target).is_some(),
        note: field_note(m, r.target, r.conflict.clone()),
        recording: m.recording == Some(r.target),
        connected,
    }
}

/// 刷新列表行（显示器页每秒轮询、切换器改字段后）：行数不变时就地更新 `current` 的各行并返回 `None`
/// （换掉整个模型会重建各行，焦点所在的录制框或下拉框随之销毁，焦点与悬停丢失）；行数变了返回要换上的新模型。
fn sync_rows<T: Clone + 'static>(current: &ModelRc<T>, rows: Vec<T>) -> Option<ModelRc<T>> {
    match current.as_any().downcast_ref::<VecModel<T>>() {
        Some(v) if v.row_count() == rows.len() => {
            for (i, r) in rows.into_iter().enumerate() {
                v.set_row_data(i, r);
            }
            None
        }
        _ => Some(ModelRc::new(VecModel::from(rows))),
    }
}

/// 列表行转成界面行：每个类别的第一行带类别标题；录制未保存的原因优先于未生效原因显示。
/// `categories` 是布局动作的全部类别，用来给每行标出类别序号（自定义尺寸没有类别，传空）。
fn ui_rows(
    rows: &[BindingRow],
    m: &Model,
    categories: &[String],
    summary: impl Fn(usize) -> String,
) -> ModelRc<ShortcutRow> {
    let v: Vec<ShortcutRow> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| ShortcutRow {
            category: r.category.clone().into(),
            category_index: categories
                .iter()
                .position(|c| *c == r.category)
                .and_then(|k| i32::try_from(k).ok())
                .unwrap_or(0),
            header: i == 0 || rows[i - 1].category != r.category,
            last: rows.get(i + 1).is_none_or(|n| n.category != r.category),
            label: r.label.clone().into(),
            summary: summary(i).into(),
            key: r.key.clone().into(),
            keys: keycaps_model(&r.keys),
            bound: binding(&m.cfg, r.target).is_some(),
            note: field_note(m, r.target, r.conflict.clone()),
            recording: m.recording == Some(r.target),
            icon: match r.target {
                BindingTarget::Action(a) => layout_icons::layout_icon(a),
                _ => slint::Image::default(),
            },
        })
        .collect();
    ModelRc::new(VecModel::from(v))
}

/// 自定义尺寸行的说明：宽 × 高 · 位置 · 目标显示器。
fn custom_summary(c: &CustomSize, lang: Lang) -> String {
    const POSITIONS: [Label; 10] = [
        i18n::ACTION_CENTER,
        i18n::POSITION_TOP,
        i18n::POSITION_BOTTOM,
        i18n::POSITION_LEFT,
        i18n::POSITION_RIGHT,
        i18n::ACTION_TOP_LEFT,
        i18n::ACTION_TOP_RIGHT,
        i18n::ACTION_BOTTOM_LEFT,
        i18n::ACTION_BOTTOM_RIGHT,
        i18n::CUSTOM_ORIGIN,
    ];
    let f = custom_form(c);
    let side = |t: String, keep: &str| if t.is_empty() { keep.to_owned() } else { t };
    let display = match c.display {
        TargetDisplay::Same => i18n::CURRENT_SCREEN.text(lang).to_owned(),
        TargetDisplay::Next => i18n::NEXT_SCREEN.text(lang).to_owned(),
        TargetDisplay::Previous => i18n::PREVIOUS_SCREEN.text(lang).to_owned(),
        TargetDisplay::Index(i) => lang.display_number(i + 1),
    };
    format!(
        "{} × {} · {} · {display}",
        side(f.width, i18n::KEEP_WIDTH.text(lang)),
        side(f.height, i18n::KEEP_HEIGHT.text(lang)),
        POSITIONS[f.position].text(lang)
    )
}

/// 让窗口到最前。
fn raise(ui: &AppWindow) {
    let _ = ui.show();
    ui.window().with_winit_window(|w| w.focus_window());
}

/// 页面切换后的处理（见 `App::page_changed`）。切页可能发生在处理消息的 `with_app` 里
/// （如 Raise 切到引导页），而显示窗口时界面会当场执行页面变化回调；推到下一轮事件循环再处理，避免重入 `with_app`。
fn on_page_changed(ui: &AppWindow) {
    ui.on_page_changed(|_| {
        slint::Timer::single_shot(Duration::ZERO, || with_app(App::page_changed));
    });
}

/// 打开窗口前让它完整落在光标所在显示器的可用区域内：默认尺寸放不下时缩小，并在可用区域内居中。
/// 小屏幕或高缩放下（如 150% 缩放的 1800×1130），默认尺寸加标题栏会超出可用区域，侧栏底部的按钮够不到；
/// Windows 还会把新窗口逐次错开往下放。缩小后不低于 `app.slint` 的最小尺寸。
fn fit_window(ui: &AppWindow) {
    /// 默认内容尺寸，与 `app.slint` 的 `preferred-width` / `preferred-height` 一致（逻辑像素）。
    const PREFERRED: (f32, f32) = (920.0, 680.0);
    /// 标题栏与边框估计占用的高度，以及与可用区域边缘留出的空隙（逻辑像素）。
    const CHROME: f32 = 40.0;
    const GAP: f32 = 16.0;
    let displays = tabtile_platform::displays();
    let Some(d) = tabtile_platform::cursor_display(&displays)
        .and_then(|i| displays.get(i))
        .or(displays.first())
    else {
        return;
    };
    // macOS 的显示器坐标是逻辑点；Windows 是物理像素，按该显示器的缩放系数换算。
    let scale = if cfg!(windows) { d.scale as f32 } else { 1.0 };
    let (work_w, work_h) = (d.work.w as f32 / scale, d.work.h as f32 / scale);
    let w = PREFERRED.0.min(work_w - 2.0 * GAP);
    let h = PREFERRED.1.min(work_h - CHROME - 2.0 * GAP);
    ui.window().set_size(slint::LogicalSize::new(w, h));
    let (dx, dy) = (
        ((work_w - w) / 2.0).max(0.0),
        ((work_h - h - CHROME) / 2.0).max(0.0),
    );
    // macOS 上窗口创建前设的位置被当作内容区原点（不含标题栏），下移标题栏的预留高度，外框才居中。
    #[cfg(target_os = "macos")]
    ui.window().set_position(slint::LogicalPosition::new(
        d.work.x as f32 + dx,
        d.work.y as f32 + dy + CHROME,
    ));
    #[cfg(windows)]
    ui.window().set_position(slint::PhysicalPosition::new(
        d.work.x + (dx * scale).round() as i32,
        d.work.y + (dy * scale).round() as i32,
    ));
}

/// 用界面语言生成自动检查说明，按关闭、新版本、已跳过、检查时间的顺序显示。`now` 为 Unix 秒。
fn update_status_text(lang: Lang, enabled: bool, status: &UpdateStatus, now: u64) -> String {
    if !enabled {
        return i18n::UPDATE_OFF.text(lang).into();
    }
    if let Some(new) = &status.available {
        return lang.update_found(&new.version);
    }
    if let Some(version) = &status.skipped {
        return lang.update_skipped(version);
    }
    let Some(last) = status.last_check else {
        return i18n::UPDATE_NEVER.text(lang).into();
    };
    let ago = match now.saturating_sub(last) {
        s if s < 60 => i18n::AGO_JUST_NOW.text(lang).into(),
        s if s < 3_600 => lang.ago_minutes(s / 60),
        s if s < 86_400 => lang.ago_hours(s / 3_600),
        s => lang.ago_days(s / 86_400),
    };
    lang.update_latest(&ago)
}

/// 用系统默认浏览器打开链接。
fn open_link(url: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(windows)]
    let _ = std::process::Command::new("cmd")
        .args(["/c", "start", "", url])
        .spawn();
}

/// 通用页的序号与配置语言。未知序号不提交。
fn language_option(index: i32) -> Option<Language> {
    match index {
        0 => Some(Language::System),
        1 => Some(Language::ZhHans),
        2 => Some(Language::En),
        _ => None,
    }
}

/// 返回语言偏好在通用页的选项序号。
fn language_index(pref: Language) -> i32 {
    match pref {
        Language::System => 0,
        Language::ZhHans => 1,
        Language::En => 2,
    }
}

/// 选择内置翻译，中文使用源文；打包目录不可用时返回 Slint 错误。
fn select_language(lang: Lang) -> Result<(), slint::PlatformError> {
    slint::select_bundled_translation(match lang {
        Lang::En => "en",
        Lang::Zh => "",
    })
    .map_err(|e| e.to_string().into())
}

/// 读取常驻程序传入的连接地址与首次显示语言；未指定时使用中文。
fn launch_args() -> (Option<String>, Lang) {
    let mut args = std::env::args().skip(1);
    let mut endpoint = None;
    let mut lang = Lang::Zh;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--ipc" => endpoint = args.next(),
            "--lang" => {
                lang = if args.next().as_deref() == Some("en") {
                    Lang::En
                } else {
                    Lang::Zh
                }
            }
            _ => {}
        }
    }
    (endpoint, lang)
}

/// 将当前语言下的样式卡文字交给界面，保留已加载的图标。
fn show_sample_texts(ui: &AppWindow, lang: Lang) {
    let entries = samples::sample_texts(lang);
    ui.set_sample_names(ModelRc::from(
        entries.map(|(name, _)| name.into()).as_slice(),
    ));
    ui.set_sample_titles(ModelRc::from(
        entries.map(|(_, title)| title.into()).as_slice(),
    ));
}

/// 首次创建窗口时在后台读取三枚图标，取不到的位置保持占位图。
fn load_sample_icons(ui: &AppWindow) {
    let paths = samples::icon_paths();
    ui.set_sample_icons(ModelRc::new(VecModel::from(vec![
        slint::Image::default();
        paths.len()
    ])));
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let icons = samples::pick_icons(&paths, tabtile_platform::load_icons);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let images: Vec<slint::Image> = icons
                .into_iter()
                .map(|icon| {
                    icon.map_or_else(slint::Image::default, |b| {
                        slint::Image::from_rgba8_premultiplied(slint::SharedPixelBuffer::<
                            slint::Rgba8Pixel,
                        >::clone_from_slice(
                            &b.rgba, b.width, b.height
                        ))
                    })
                })
                .collect();
            ui.set_sample_icons(ModelRc::new(VecModel::from(images)));
        });
    });
}

/// 将导入预览的摘要和警告按行写入确认框。
fn show_import(ui: &AppWindow, p: &ImportPreview) {
    let texts = |v: &[String]| {
        ModelRc::new(VecModel::from(
            v.iter()
                .map(|s| slint::SharedString::from(s.as_str()))
                .collect::<Vec<_>>(),
        ))
    };
    ui.set_import_lines(texts(&p.lines));
    ui.set_import_warnings(texts(&p.warnings));
}

// 第 0 项留给「未设置」，录入和载入都按 F 键编号选中菜单项。
fn function_index(key: tabtile_core::shortcut::Key) -> Option<i32> {
    ROW.iter().position(|&k| k == key).map(|i| i as i32 + 1)
}

fn function_row(rule: &Rule, name: String) -> FunctionRow {
    let mods = rule.from.mods;
    let (target, output) = if rule.standard() {
        (ShortcutRow::default(), slint::SharedString::default())
    } else {
        (function_shortcut(rule.to), rule.to.to_string().into())
    };
    FunctionRow {
        app: rule.app.clone().into(),
        name: name.into(),
        input: function_shortcut(Output::Shortcut(rule.from)),
        target,
        output,
        key_index: function_index(rule.from.key).unwrap_or_default(),
        ctrl: mods.ctrl,
        alt: mods.alt,
        shift: mods.shift,
        cmd: mods.cmd,
    }
}

fn function_shortcut(output: Output) -> ShortcutRow {
    let keys = model::function_keycaps(output);
    ShortcutRow {
        key: keys.concat().into(),
        keys: keycaps_model(&keys),
        bound: true,
        ..Default::default()
    }
}

/// 创建带最新发布页地址的设置窗口，初始化失败时返回平台错误。
fn new_window() -> Result<AppWindow, slint::PlatformError> {
    let ui = AppWindow::new()?;
    ui.on_function_shortcut(|value| {
        if value.trim().is_empty() {
            return ShortcutRow::default();
        }
        match Output::parse(&value) {
            Some(output) => function_shortcut(output),
            // 非空但没有合法键帽的草稿仍可清除，界面提示无效并禁止保存。
            None => ShortcutRow {
                bound: true,
                ..Default::default()
            },
        }
    });
    ui.set_releases_url(releases_url().into());
    ui.set_repo_url(REPO_URL.into());
    Ok(ui)
}

/// 打开设置窗口并运行事件循环，初始化或运行失败时返回平台错误。
fn main() -> Result<(), slint::PlatformError> {
    // 设置进程与常驻进程同属一个应用包（包标为菜单栏应用），默认会被当作后台代理应用：没有程序坞图标、窗口不会成为前台。
    // 设置窗口打开期间改为普通应用，并在启动时激活。
    #[cfg(target_os = "macos")]
    {
        use slint::winit_030::winit::platform::macos::{
            ActivationPolicy, EventLoopBuilderExtMacOS,
        };
        let mut builder = slint::winit_030::winit::event_loop::EventLoop::<
            slint::winit_030::SlintEvent,
        >::with_user_event();
        builder
            .with_activation_policy(ActivationPolicy::Regular)
            .with_activate_ignoring_other_apps(true);
        // 标题栏透明、内容延伸到标题栏下：红黄绿按钮浮在侧栏上，顶部空白仍可拖动窗口；窗口标题只用于窗口列表，不画出来。
        use slint::winit_030::winit::platform::macos::WindowAttributesExtMacOS;
        slint::BackendSelector::new()
            .with_winit_window_attributes_hook(|a| {
                a.with_titlebar_transparent(true)
                    .with_fullsize_content_view(true)
                    .with_title_hidden(true)
            })
            .with_winit_event_loop_builder(builder)
            .select()?;
    }
    let (endpoint, lang) = launch_args();
    let ui = new_window()?;
    select_language(lang)?;
    ui.set_mac(cfg!(target_os = "macos"));
    ui.set_unified_titlebar(cfg!(target_os = "macos"));
    show_sample_texts(&ui, lang);
    load_sample_icons(&ui);
    let connected = endpoint.as_deref().and_then(|ep| {
        conn::start(
            ep,
            |msg| {
                let _ = slint::invoke_from_event_loop(move || with_app(|a| a.on_msg(msg)));
            },
            || {
                let _ = slint::invoke_from_event_loop(|| with_app(|a| a.on_close()));
            },
        )
        .ok()
    });
    match connected {
        None => ui.set_fatal(i18n::NOT_RUNNING.text(lang).into()),
        Some(conn) => APP.with_borrow_mut(|app| {
            *app = Some(App::new(&ui, conn, lang));
        }),
    }

    #[cfg(target_os = "macos")]
    if let Some(endpoint) = endpoint {
        // 设置窗口和主程序同属一个应用包，普通 open 只会激活当前窗口，必须用 -n 启动新实例。
        let open = |bundle: &Path| {
            if let Ok(mut child) = std::process::Command::new("/usr/bin/open")
                .arg("-n")
                .arg(bundle)
                .spawn()
            {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
        };
        ui.on_reopen(move || {
            with_app(|app| {
                let Some((protocol, bundle)) = app.begin_reopen() else {
                    return;
                };
                let endpoint = endpoint.clone();
                std::thread::spawn(move || {
                    let timing = reopen::Timing {
                        quit: Duration::from_secs(10),
                        launch: Duration::from_secs(15),
                    };
                    let result = reopen::run(&endpoint, protocol, timing, || open(&bundle));
                    let _ = slint::invoke_from_event_loop(move || {
                        with_app(|a| a.finish_reopen(result))
                    });
                });
            });
        });
    }

    ui.on_language_changed(|i| {
        if let Some(pref) = language_option(i) {
            with_app(|a| {
                a.edit(|c| {
                    c.language = pref;
                    Ok(())
                })
            });
        }
    });
    ui.on_login_toggled(|on| {
        with_app(|a| {
            a.model
                .request(&a.conn, |seq| ClientMsg::SetLoginItem { seq, enabled: on })
        })
    });
    ui.on_menu_icon_toggled(|on| {
        with_app(|a| {
            a.edit(|c| {
                c.menu_icon = on;
                Ok(())
            })
        })
    });
    ui.on_install_update(|| with_app(|a| a.conn.send(&ClientMsg::InstallUpdate)));
    ui.on_update_check_toggled(|on| {
        with_app(|a| {
            a.edit(|c| {
                c.update_check = on;
                Ok(())
            })
        })
    });
    ui.on_repeat_mode_changed(|i| {
        with_app(|a| {
            a.edit(|c| {
                c.layout.repeat_mode = match i {
                    0 => RepeatMode::None,
                    2 => RepeatMode::AcrossDisplays,
                    _ => RepeatMode::CycleSize,
                };
                Ok(())
            })
        })
    });
    ui.on_gap_edited(|text| {
        with_app(|a| {
            let same = text.trim().parse::<f64>().ok() == Some(a.model.cfg.layout.gap);
            if same {
                // 数值没变：把输入规范成配置里的写法（如 “0.0” 显示为 “0”）。
                a.gap_text.borrow_mut().reset();
                if let Some(ui) = a.ui.upgrade() {
                    a.refresh(&ui);
                }
                return;
            }
            a.edit(|c| set_gap(c, &text));
        })
    });
    ui.on_drag_enabled_toggled(|on| with_app(|a| a.edit(|c| set_drag_enabled(c, on))));
    ui.on_hyper_selected(|i| with_app(|a| a.select_hyper(i)));
    ui.on_hyper_tap_selected(|i| {
        let tap = if i == 0 {
            TapAction::CapsLock
        } else {
            TapAction::Nothing
        };
        with_app(|a| a.edit(move |c| set_hyper_tap(c, tap)));
    });
    ui.on_hyper_relay_selected(|i| {
        if let Some(&relay) = usize::try_from(i).ok().and_then(|i| HyperRelay::ALL.get(i)) {
            with_app(|a| a.edit(move |c| set_hyper_relay(c, relay)));
        }
    });
    ui.on_hyper_dialog_confirm(|| with_app(|a| a.answer_hyper(true)));
    ui.on_hyper_dialog_cancel(|| with_app(|a| a.answer_hyper(false)));
    ui.on_hyper_dialog_dismiss(|| with_app(App::dismiss_hyper));
    ui.on_hover_toggled(|which, on| {
        with_app(|a| {
            let which = usize::try_from(which).unwrap_or(usize::MAX);
            a.edit(move |c| set_hover_toggle(c, which, on));
        })
    });
    ui.on_hover_delay_changed(|i| {
        with_app(|a| {
            let i = usize::try_from(i).unwrap_or(usize::MAX);
            a.edit(move |c| set_hover_delay(c, i));
        })
    });
    ui.on_hover_key_changed(|i| {
        with_app(|a| {
            let i = usize::try_from(i).unwrap_or(usize::MAX);
            a.edit(move |c| set_hover_pause_key(c, i));
        })
    });
    ui.on_drag_mod_toggled(|kind, index| {
        with_app(|a| {
            let kind = if kind == 0 {
                DragKind::Move
            } else {
                DragKind::Resize
            };
            let index = usize::try_from(index).unwrap_or(0);
            // 先在副本上试改：不合法时只在分组下方说明，不提交。
            let mut probe = a.model.cfg.clone();
            match toggle_drag_mod(&mut probe, kind, index) {
                Ok(()) => {
                    a.drag_error.clear();
                    a.edit(|c| toggle_drag_mod(c, kind, index));
                }
                Err(e) => {
                    a.drag_error = e.text(a.model.lang).into();
                    if let Some(ui) = a.ui.upgrade() {
                        a.refresh(&ui);
                    }
                }
            }
        })
    });
    ui.on_gap_outer_toggled(|on| {
        with_app(|a| {
            a.edit(|c| {
                c.layout.gap_outer = on;
                Ok(())
            })
        })
    });
    // 关闭错误提示条：清掉提示，状态文字回到“修改即时生效”。
    ui.on_status_dismissed(|| {
        with_app(|a| {
            a.model.notice = None;
            if let Some(ui) = a.ui.upgrade() {
                a.refresh(&ui);
            }
        })
    });
    // 退出常驻程序；常驻程序退出后连接断开，设置程序随之退出。
    ui.on_quit_app(|| with_app(|a| a.conn.send(&ClientMsg::Quit)));
    ui.on_open_permission(|i| {
        let which = if i == 0 {
            Permission::Accessibility
        } else {
            Permission::ScreenCapture
        };
        with_app(|a| a.conn.send(&ClientMsg::OpenPermissionSettings { which }));
    });
    ui.on_bindings_query_edited(|_| {
        with_app(|a| {
            if let Some(ui) = a.ui.upgrade() {
                a.refresh(&ui);
            }
        })
    });
    let conflict = ui.global::<RecordConflict>();
    conflict.on_swap(|| with_app(|a| a.resolve_conflict(Resolve::Swap)));
    conflict.on_take(|| with_app(|a| a.resolve_conflict(Resolve::Take)));
    ui.on_binding_record(|i| {
        with_app(|a| {
            if let Some(t) = a.shown_binding(i) {
                a.record(t);
            }
        })
    });
    ui.on_binding_clear(|i| {
        with_app(|a| {
            if let Some(t) = a.shown_binding(i) {
                a.edit(move |c| set_binding(c, t, None).map(|_| ()));
            }
        })
    });
    ui.on_custom_record(|i| {
        with_app(|a| {
            if let Ok(i) = usize::try_from(i) {
                a.record(BindingTarget::Custom(i));
            }
        })
    });
    ui.on_custom_clear(|i| {
        with_app(|a| {
            if let Ok(i) = usize::try_from(i) {
                a.edit(move |c| set_binding(c, BindingTarget::Custom(i), None).map(|_| ()));
            }
        })
    });
    ui.on_display_record(|i| {
        with_app(|a| {
            if let Ok(i) = usize::try_from(i) {
                a.record(BindingTarget::Display(i));
            }
        })
    });
    ui.on_display_clear(|i| {
        with_app(|a| {
            if let Ok(i) = usize::try_from(i) {
                a.edit(move |c| set_binding(c, BindingTarget::Display(i), None).map(|_| ()));
            }
        })
    });
    ui.on_display_adjacent_record(|i| {
        with_app(|a| {
            if let Some(t) = a.adjacent_target(i) {
                a.record(t);
            }
        })
    });
    ui.on_display_adjacent_clear(|i| {
        with_app(|a| {
            if let Some(t) = a.adjacent_target(i) {
                a.edit(move |c| set_binding(c, t, None).map(|_| ()));
            }
        })
    });
    on_page_changed(&ui);
    ui.on_custom_add(|| with_app(|a| a.open_custom(None)));
    ui.on_custom_edit(|i| with_app(|a| a.open_custom(usize::try_from(i).ok())));
    ui.on_custom_delete(|i| {
        with_app(|a| {
            if let Ok(i) = usize::try_from(i) {
                a.edit(move |c| delete_custom(c, i));
            }
        })
    });
    ui.on_custom_save(|f| with_app(|a| a.save_custom(&f)));
    ui.on_custom_edited(|f| {
        with_app(|a| {
            if let Some(ui) = a.ui.upgrade() {
                a.preview_form = form_of(&f);
                a.update_preview(&ui, &a.preview_form);
            }
        })
    });
    ui.on_custom_cancel(|| {
        with_app(|a| {
            if let Some(ui) = a.ui.upgrade() {
                ui.set_custom_dialog(false);
            }
        })
    });
    ui.on_switcher_select(|_| {
        with_app(|a| {
            if let Some(ui) = a.ui.upgrade() {
                a.refresh(&ui);
            }
        })
    });
    ui.on_switcher_add(|| with_app(|a| a.record(BindingTarget::NewSwitcherSet)));
    ui.on_switcher_delete(|| {
        with_app(|a| {
            let cur = a.current_set();
            a.edit(move |c| delete_set(c, cur));
        })
    });
    ui.on_switcher_record(|| {
        with_app(|a| {
            let cur = a.current_set();
            a.record(BindingTarget::SwitcherSet(cur));
        })
    });
    ui.on_switcher_style_changed(|i| {
        with_app(|a| {
            let cur = a.current_set();
            if let Ok(i) = usize::try_from(i) {
                a.edit(move |c| set_field(c, cur, SetField::Style, i));
            }
        })
    });
    ui.on_switcher_field_changed(|f, i| {
        with_app(|a| {
            let cur = a.current_set();
            let field = usize::try_from(f).ok().and_then(|f| SET_FIELDS.get(f));
            if let (Some((field, _)), Ok(i)) = (field, usize::try_from(i)) {
                let field = *field;
                a.edit(move |c| set_field(c, cur, field, i));
            }
        })
    });
    ui.on_switcher_hints_toggled(|on| {
        with_app(|a| {
            let cur = a.current_set();
            a.edit(move |c| set_show_hints(c, cur, on));
        })
    });
    ui.on_switcher_group_toggled(|on| {
        with_app(|a| {
            let cur = a.current_set();
            a.edit(move |c| set_group_by_app(c, cur, on));
        })
    });
    ui.on_switcher_browser_tabs_toggled(|on| {
        with_app(|a| {
            let cur = a.current_set();
            a.edit(move |c| set_browser_tabs(c, cur, on));
        })
    });
    ui.on_switcher_position_changed(|i| {
        with_app(|a| {
            a.edit(move |c| {
                c.switcher.position = match i {
                    1 => OverlayPosition::FocusedWindowScreen,
                    2 => OverlayPosition::PrimaryScreen,
                    _ => OverlayPosition::MouseScreen,
                };
                Ok(())
            })
        })
    });
    ui.on_switcher_delay_edited(|text| {
        with_app(|a| {
            let same = text.trim().parse::<u32>().ok() == Some(a.model.cfg.switcher.show_delay_ms);
            if same {
                a.delay_text.borrow_mut().reset();
                if let Some(ui) = a.ui.upgrade() {
                    a.refresh(&ui);
                }
                return;
            }
            a.edit(|c| set_show_delay(c, &text));
        })
    });
    #[cfg(target_os = "macos")]
    ui.on_record_function(|field| with_app(|a| a.record_function(field)));
    ui.on_save_function(|app, input, output| {
        with_app(|a| a.edit(|cfg| model::save_function(cfg, &app, &input, &output)))
    });
    ui.on_remove_function(|i| {
        with_app(|a| {
            if let Ok(i) = usize::try_from(i) {
                a.edit(|cfg| model::remove_function(cfg, i));
            }
        });
    });
    ui.on_add_running(|t| {
        with_app(|a| {
            a.pick_for = table(t);
            a.apps.clear();
            if let Some(ui) = a.ui.upgrade() {
                ui.set_picker_apps(ModelRc::default());
                ui.set_picker_loading(true);
                ui.set_picker_open(true);
            }
            a.conn.send(&ClientMsg::ListApps);
        })
    });
    ui.on_picker_choose(|i| {
        with_app(|a| {
            let id = usize::try_from(i)
                .ok()
                .and_then(|i| a.apps.get(i))
                .map(|app| app.id.clone());
            if let Some(ui) = a.ui.upgrade() {
                ui.set_picker_open(false);
            }
            if let Some(id) = id {
                a.add_app(&id);
            }
        })
    });
    ui.on_picker_cancel(|| {
        with_app(|a| {
            if let Some(ui) = a.ui.upgrade() {
                ui.set_picker_open(false);
            }
        })
    });
    ui.on_exception_mode_changed(|i, mode| {
        with_app(|a| {
            if let (Ok(i), Ok(mode)) = (usize::try_from(i), usize::try_from(mode)) {
                a.edit(move |c| set_exception_mode(c, i, mode));
            }
        })
    });
    ui.on_exception_hide_toggled(|i, on| {
        with_app(|a| {
            if let Ok(i) = usize::try_from(i) {
                a.edit(move |c| set_exception_hide(c, i, on));
            }
        })
    });
    ui.on_delete_exception(|i| {
        with_app(|a| {
            if let Ok(i) = usize::try_from(i) {
                a.edit(move |c| delete_exception(c, i));
            }
        })
    });
    ui.on_delete_ignored(|i| {
        with_app(|a| {
            if let Ok(i) = usize::try_from(i) {
                a.edit(move |c| delete_ignored(c, i));
            }
        })
    });
    ui.on_delete_hover_ignored(|i| {
        with_app(|a| {
            if let Ok(i) = usize::try_from(i) {
                a.edit(move |c| delete_hover_ignored(c, i));
            }
        })
    });
    // 文件对话框都在 with_app 之外打开：模态循环期间界面线程仍会处理其他回调，避免重入借用。
    ui.on_add_file(move |t| {
        let lang = APP.with_borrow(|app| app.as_ref().map_or(lang, |a| a.model.lang));
        let Some(path) = pick_app_file(lang) else {
            return;
        };
        with_app(|a| {
            a.pick_for = table(t);
            a.conn.send(&ClientMsg::AppFromPath {
                path: path.to_string_lossy().into_owned(),
            });
        });
    });
    ui.on_import_file(|| {
        let mut dialog = rfd::FileDialog::new().add_filter("JSON", &["json"]);
        if let Some(dir) = home_dir() {
            dialog = dialog.set_directory(dir);
        }
        let Some(path) = dialog.pick_file() else {
            return;
        };
        with_app(|a| {
            let Some(ui) = a.ui.upgrade() else { return };
            let lang = a.model.lang;
            let preview = std::fs::read_to_string(&path)
                .map_err(|e| lang.import_failed(&e.to_string()))
                .and_then(|text| import_preview(&text, cfg!(windows), lang).map(|p| (text, p)));
            match preview {
                Err(e) => {
                    a.model.on_error(e);
                    a.refresh(&ui);
                }
                Ok((text, p)) => {
                    show_import(&ui, &p);
                    ui.set_import_open(true);
                    a.import = Some((text, p));
                }
            }
        });
    });
    ui.on_import_confirm(|| {
        with_app(|a| {
            let Some(ui) = a.ui.upgrade() else { return };
            ui.set_import_open(false);
            if let Some((_, p)) = a.import.take() {
                a.model.request(&a.conn, |seq| ClientMsg::Import {
                    seq,
                    config: p.config,
                });
                a.refresh(&ui);
            }
        })
    });
    ui.on_import_cancel(|| {
        with_app(|a| {
            a.import = None;
            if let Some(ui) = a.ui.upgrade() {
                ui.set_import_open(false);
            }
        })
    });
    ui.on_export_file(|| {
        let mut dialog = rfd::FileDialog::new()
            .add_filter("JSON", &["json"])
            .set_file_name("tabtile-config.json");
        if let Some(dir) = home_dir() {
            dialog = dialog.set_directory(dir);
        }
        let Some(dest) = dialog.save_file() else {
            return;
        };
        with_app(|a| {
            let Some(state) = &a.model.state else { return };
            let result = export_allowed(&dest, Path::new(&state.config_path))
                .map_err(|e| e.text(a.model.lang).to_owned())
                .and_then(|()| {
                    std::fs::write(&dest, to_json_string(&a.model.cfg))
                        .map_err(|e| a.model.lang.export_failed(e))
                });
            if let Err(e) = result {
                a.model.on_error(e);
                if let Some(ui) = a.ui.upgrade() {
                    a.refresh(&ui);
                }
            }
        });
    });
    ui.on_open_link(|url| open_link(&url));
    ui.on_quit(|| {
        let _ = slint::quit_event_loop();
    });

    // 每秒向常驻程序取一次状态的页面：显示器页（5，两平台，感知显示器增减与排布变化），
    // 以及 macOS 的权限页（1）与引导页（9）（感知用户在系统设置里的即时授权）。
    let _state_poll = {
        let timer = slint::Timer::default();
        let weak = ui.as_weak();
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(1),
            move || {
                if weak.upgrade().is_some_and(|ui| {
                    let page = ui.get_page();
                    ui.window().is_visible()
                        && (page == 5 || (cfg!(target_os = "macos") && matches!(page, 1 | 9)))
                }) {
                    with_app(|a| a.conn.send(&ClientMsg::GetState));
                }
            },
        );
        timer
    };
    // 窗口事件钩子只能注册一个（后注册的会替换先注册的），以下两件事都在这里处理：
    // 1. 窗口失焦时取消录制，重新获得焦点时刷新应用功能键提示。
    // 2. 关闭窗口的惯用快捷键：macOS ⌘W，Windows Ctrl+W（Alt+F4 由系统提供）。放在窗口事件层而不放在界面的
    //    FocusScope 里：弹层关闭后界面可能没有焦点元素，按键就无处投递。
    {
        use winit::event::{ElementState, WindowEvent};
        use winit::keyboard::{Key, ModifiersState};
        use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
        let close_mods = if cfg!(target_os = "macos") {
            ModifiersState::SUPER
        } else {
            ModifiersState::CONTROL
        };
        let mut mods = ModifiersState::empty();
        ui.window().on_winit_window_event(move |_, event| {
            match event {
                #[cfg(target_os = "macos")]
                WindowEvent::Focused(true) => {
                    slint::Timer::single_shot(Duration::ZERO, || {
                        with_app(|a| a.request_function_state())
                    });
                }
                WindowEvent::Focused(false) => with_app(|a| {
                    #[cfg(target_os = "macos")]
                    a.cancel_function();
                    if a.model.recording.is_some() {
                        a.conn.send(&ClientMsg::CancelRecord);
                    }
                }),
                WindowEvent::ModifiersChanged(m) => mods = m.state(),
                WindowEvent::KeyboardInput { event, .. }
                    if event.state == ElementState::Pressed
                        && mods == close_mods
                        && event.key_without_modifiers() == Key::Character("w".into()) =>
                {
                    let _ = slint::quit_event_loop();
                    return slint::winit_030::EventResult::PreventDefault;
                }
                _ => {}
            }
            slint::winit_030::EventResult::Propagate
        });
    }
    fit_window(&ui);
    let result = ui.run();
    // Windows 命名管道的最后一个句柄可能需要启动后台清理线程，必须在进程进入 TLS 析构前释放。
    drop(APP.take());
    result
}

#[cfg(test)]
mod tests;
