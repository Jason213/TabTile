//! 测试替身：记录调用序列、按脚本返回窗口状态的 `FakeOps`，以及记录注册情况的 `FakeHost`。

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use tabtile_core::shortcut::Shortcut;
use tabtile_platform::{Display, HotkeyError, PlatformError, Rect, WindowInfo};

use crate::pipeline::WindowOps;
use crate::state::HotkeyHost;

/// 平台替身与界面替身共用的调用顺序记录。
pub type Journal = Rc<RefCell<Vec<String>>>;

thread_local! {
    /// 本线程记下的日志（测试各在自己的线程上运行）。
    static LOGS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// 把日志正文记到当前线程的测试记录器。
struct TestLog;

impl log::Log for TestLog {
    fn enabled(&self, _m: &log::Metadata) -> bool {
        true
    }

    fn log(&self, r: &log::Record) {
        LOGS.with(|l| l.borrow_mut().push(r.args().to_string()));
    }

    fn flush(&self) {}
}

/// 开始记录本线程的日志：第一次调用时装上全局测试记录器，并清空本线程已记下的。
pub fn capture_logs() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let _ = log::set_logger(&TestLog);
        log::set_max_level(log::LevelFilter::Info);
    });
    LOGS.with(|l| l.borrow_mut().clear());
}

/// 本线程记下的日志正文（不含级别与目标）。
pub fn logged() -> Vec<String> {
    LOGS.with(|l| l.borrow().clone())
}

/// 三个窗口的快照：窗口 1、2、3 分属应用 a、b、c，在第 0 屏、当前桌面。
pub fn three_windows() -> tabtile_core::switcher::Snapshot {
    let w = |key: u64, app: &str| tabtile_core::switcher::WindowRecord {
        key,
        pid: key as u32 * 10,
        app: app.into(),
        app_name: app.to_uppercase(),
        icon_path: format!("/{app}"),
        title: format!("t{key}"),
        minimized: false,
        fullscreen: false,
        app_hidden: false,
        on_current_desktop: Some(true),
        display: Some(0),
        size: (0, 0),
    };
    tabtile_core::switcher::Snapshot {
        windows: vec![w(1, "a"), w(2, "b"), w(3, "c")],
        ..Default::default()
    }
}

/// 当前平台默认配置里绑定了快捷键的布局动作个数（两平台的默认表不同）。
pub fn default_binding_count() -> usize {
    tabtile_core::config::default_bindings(cfg!(windows))
        .values()
        .filter(|v| v.is_some())
        .count()
}
/// 按脚本返回结果的窗口操作。
pub struct FakeOps {
    pub calls: RefCell<Vec<String>>,
    /// `info()` 依次返回的状态；用完后一直返回最后一个。
    pub infos: RefCell<VecDeque<WindowInfo>>,
    last_info: RefCell<Option<WindowInfo>>,
    /// `displays()` 依次返回的列表；用完后一直返回最后一个。
    pub displays: RefCell<VecDeque<Vec<Display>>>,
    last_displays: RefCell<Vec<Display>>,
    /// 应用的最小宽度：`set_frame` 回读宽度不小于它。
    pub min_w: i32,
    pub exit_result: RefCell<Option<PlatformError>>,
    pub fail_set_frame: bool,
    /// 窗口不响应移动：`set_frame` 成功返回，但回读外框始终是这个值。
    pub stuck: Option<Rect>,
    /// 下一次 `set_frame` 返回的错误（只用一次）。
    pub set_frame_error: RefCell<Option<PlatformError>>,
}

impl FakeOps {
    pub fn new(infos: Vec<WindowInfo>, displays: Vec<Vec<Display>>) -> Self {
        FakeOps {
            calls: RefCell::new(Vec::new()),
            infos: RefCell::new(infos.into()),
            last_info: RefCell::new(None),
            displays: RefCell::new(displays.into()),
            last_displays: RefCell::new(Vec::new()),
            min_w: 0,
            exit_result: RefCell::new(None),
            fail_set_frame: false,
            stuck: None,
            set_frame_error: RefCell::new(None),
        }
    }

    /// 只看调用名（去掉参数）。
    pub fn names(&self) -> Vec<String> {
        self.calls
            .borrow()
            .iter()
            .map(|c| c.split('(').next().unwrap_or_default().to_owned())
            .collect()
    }

    /// 是否有任何写操作。
    pub fn wrote(&self) -> bool {
        self.names()
            .iter()
            .any(|n| n == "set_frame" || n == "set_maximized" || n == "exit_fullscreen")
    }
}

impl WindowOps for FakeOps {
    type W = ();

    fn info(&self, _w: &()) -> Result<WindowInfo, PlatformError> {
        self.calls.borrow_mut().push("info".into());
        if let Some(i) = self.infos.borrow_mut().pop_front() {
            *self.last_info.borrow_mut() = Some(i);
        }
        self.last_info.borrow().clone().ok_or(PlatformError::Gone)
    }

    fn displays(&self) -> Vec<Display> {
        self.calls.borrow_mut().push("displays".into());
        if let Some(d) = self.displays.borrow_mut().pop_front() {
            *self.last_displays.borrow_mut() = d;
        }
        self.last_displays.borrow().clone()
    }

    fn set_frame(&self, _w: &(), r: Rect) -> Result<Rect, PlatformError> {
        self.calls
            .borrow_mut()
            .push(format!("set_frame({},{},{},{})", r.x, r.y, r.w, r.h));
        if self.fail_set_frame {
            return Err(PlatformError::AccessDenied);
        }
        if let Some(e) = self.set_frame_error.borrow_mut().take() {
            return Err(e);
        }
        if let Some(r) = self.stuck {
            return Ok(r);
        }
        Ok(Rect {
            w: r.w.max(self.min_w),
            ..r
        })
    }

    fn exit_fullscreen(&self, _w: &()) -> Result<(), PlatformError> {
        self.calls.borrow_mut().push("exit_fullscreen".into());
        match self.exit_result.borrow_mut().take() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn set_maximized(&self, _w: &(), on: bool) -> Result<(), PlatformError> {
        self.calls.borrow_mut().push(format!("set_maximized({on})"));
        Ok(())
    }
}

/// 记录注册情况的热键宿主；`fail` 中的 id 注册时返回给定错误。也记录切换器组合、拦截策略与会话控制调用。
#[derive(Default)]
pub struct FakeHost {
    pub registered: Vec<u32>,
    pub unregister_calls: usize,
    pub fail: Vec<(u32, HotkeyError)>,
    /// 最近一次设置的切换器组合与设置次数。
    pub switcher_triggers: Vec<tabtile_core::switcher::TriggerSpec>,
    /// 这些套号的正向组合设置时返回“被占用”。
    pub switcher_fail: Vec<usize>,
    pub switcher_sets: usize,
    /// 每次设置的拦截策略。
    pub policies: Vec<tabtile_platform::SwitcherPolicy>,
    /// 每次设置的鼠标拖动策略。
    pub drag_policies: Vec<Option<tabtile_platform::DragPolicy>>,
    #[cfg(target_os = "macos")]
    pub function_keys: Vec<tabtile_core::function_keys::Rule>,
    pub hover_policies: Vec<Option<tabtile_platform::HoverFocusSettings>>,
    /// 切换器会话控制调用（同 `FakeUi::calls`）。
    pub ui_calls: Vec<String>,
    /// 屏幕录制权限请求与缩略图预热调用：`request_screen_capture`、`prewarm_thumbnails`。
    pub capture_calls: Vec<&'static str>,
    /// 每次设置的菜单。
    pub menus: Vec<Vec<tabtile_platform::MenuItem>>,
    /// 每次设置的菜单栏图标可见性。
    pub menu_icon: Vec<bool>,
    /// 给用户的提示。
    pub notices: Vec<String>,
    /// 每次新版本通知的正文与备用发布页。
    pub update_notices: Vec<(String, String)>,
    /// 每次请求打开更新窗口所用的界面语言。
    pub updater_opens: Vec<tabtile_core::i18n::Lang>,
    /// 有值时模拟更新窗口打开失败。
    pub updater_error: Option<String>,
    /// `notify_update` 的返回值；`None` 为 `Shown`。
    pub update_notice_reply: Option<tabtile_platform::Notice>,
    /// 每次查询最新发布的网址，以及每次打开的网址。
    pub fetches: Vec<String>,
    pub opened: Vec<String>,
    /// 每次开始录制的 token、结束录制的次数，以及开始录制失败时的原因。
    pub recordings: Vec<u32>,
    pub record_ends: usize,
    pub record_fail: Option<String>,
    /// 请求退出的次数。
    pub quits: usize,
    /// 每次显示（按顺序编号的显示器）或隐藏（`None`）屏幕编号。
    pub numbers: Vec<Option<Vec<Display>>>,
    /// 每次设置的 Hyper Key 策略；`hyper_unavailable` 为 true 时模拟拦截层没能运行。
    pub hyper_policies: Vec<Option<tabtile_platform::HyperPolicy>>,
    pub hyper_unavailable: bool,
}

impl crate::state::SwitcherHost for FakeHost {
    fn set_switcher_hotkeys(
        &mut self,
        triggers: &[tabtile_core::switcher::TriggerSpec],
    ) -> Vec<Result<(), HotkeyError>> {
        self.switcher_triggers = triggers.to_vec();
        self.switcher_sets += 1;
        triggers
            .iter()
            .map(|t| {
                if !t.reverse && self.switcher_fail.contains(&t.set) {
                    Err(HotkeyError::Occupied)
                } else {
                    Ok(())
                }
            })
            .collect()
    }

    fn set_switcher_policy(&mut self, policy: &tabtile_platform::SwitcherPolicy) {
        self.policies.push(policy.clone());
    }

    fn set_drag_policy(&mut self, policy: Option<tabtile_platform::DragPolicy>) {
        self.drag_policies.push(policy);
    }

    fn set_hover_focus_policy(&mut self, policy: Option<tabtile_platform::HoverFocusSettings>) {
        self.hover_policies.push(policy);
    }

    #[cfg(target_os = "macos")]
    fn set_function_keys(&mut self, rules: &[tabtile_core::function_keys::Rule]) {
        self.function_keys = rules.to_vec();
    }

    fn request_screen_capture(&mut self) {
        self.capture_calls.push("request_screen_capture");
    }

    fn prewarm_thumbnails(&mut self) {
        self.capture_calls.push("prewarm_thumbnails");
    }
}

impl crate::state::MenuHost for FakeHost {
    fn set_menu(&mut self, items: &[tabtile_platform::MenuItem]) {
        self.menus.push(items.to_vec());
    }

    fn set_menu_icon_visible(&mut self, visible: bool) {
        self.menu_icon.push(visible);
    }

    fn notify(&mut self, body: &str) {
        self.notices.push(body.to_owned());
    }

    fn quit(&mut self) {
        self.quits += 1;
    }

    fn show_display_numbers(&mut self, displays: &[Display]) {
        self.numbers.push(Some(displays.to_vec()));
    }

    fn hide_display_numbers(&mut self) {
        self.numbers.push(None);
    }

    fn notify_update(&mut self, body: &str, url: &str) -> tabtile_platform::Notice {
        self.update_notices.push((body.to_owned(), url.to_owned()));
        self.update_notice_reply
            .unwrap_or(tabtile_platform::Notice::Shown)
    }

    fn fetch_release(&mut self, url: &str, _user_agent: &str) {
        self.fetches.push(url.to_owned());
    }

    fn open_url(&mut self, url: &str) {
        self.opened.push(url.to_owned());
    }

    /// 记录更新窗口请求的语言，按配置返回启动结果。
    fn show_updater(&mut self, lang: tabtile_core::i18n::Lang) -> Result<(), String> {
        self.updater_opens.push(lang);
        self.updater_error.clone().map_or(Ok(()), Err)
    }
}

/// 设置窗口请求的平台操作替身：登录项、应用识别、权限面板与设置进程启动都只记录、按字段返回。
#[derive(Default)]
pub struct FakeSettingsOps {
    /// 默认已授权，与普通 Rig 的启动条件一致。
    pub untrusted: Cell<bool>,
    pub trust_queries: RefCell<Vec<bool>>,
    pub login: Cell<Option<tabtile_platform::LoginItem>>,
    /// 登录项查询或修改返回的错误。
    pub login_error: Option<String>,
    pub login_sets: RefCell<Vec<bool>>,
    pub apps: Vec<tabtile_platform::AppEntry>,
    pub names: std::collections::HashMap<String, String>,
    pub permissions: RefCell<Vec<tabtile_ipc::Permission>>,
    /// 启动设置进程失败时的原因。
    pub spawn_error: Option<String>,
    /// 每次启动设置进程用的地址。
    pub spawned: RefCell<Vec<String>>,
    /// 先前启动的设置进程是否仍在运行。
    pub running: Cell<bool>,
    /// 平台上报的 Hyper Key 状态。
    pub hyper_health: Cell<tabtile_platform::HyperStatus>,
    #[cfg(target_os = "macos")]
    pub function_key_notice: Option<tabtile_core::i18n::Label>,
}

impl crate::settings_ops::SettingsOps for FakeSettingsOps {
    fn accessibility_trusted(&self, prompt: bool) -> bool {
        self.trust_queries.borrow_mut().push(prompt);
        !self.untrusted.get()
    }

    fn hyper_health(&self) -> tabtile_platform::HyperStatus {
        self.hyper_health.get()
    }

    #[cfg(target_os = "macos")]
    fn function_key_notice(&self, lang: tabtile_core::i18n::Lang) -> Option<String> {
        self.function_key_notice
            .map(|notice| notice.text(lang).into())
    }

    fn login_item(&self) -> Result<tabtile_platform::LoginItem, PlatformError> {
        match &self.login_error {
            Some(e) => Err(PlatformError::Os(e.clone())),
            None => Ok(self.login.get().unwrap_or(tabtile_platform::LoginItem::Off)),
        }
    }

    fn set_login_item(&self, enabled: bool) -> Result<(), PlatformError> {
        self.login_sets.borrow_mut().push(enabled);
        if let Some(e) = &self.login_error {
            return Err(PlatformError::Os(e.clone()));
        }
        self.login.set(Some(if enabled {
            tabtile_platform::LoginItem::On
        } else {
            tabtile_platform::LoginItem::Off
        }));
        Ok(())
    }

    fn running_apps(&self) -> Vec<tabtile_platform::AppEntry> {
        self.apps.clone()
    }

    fn app_from_path(&self, path: &std::path::Path) -> Option<tabtile_platform::AppEntry> {
        self.apps.iter().find(|a| path.ends_with(&a.id)).cloned()
    }

    fn app_name(&self, id: &str) -> Option<String> {
        self.names.get(id).cloned()
    }

    fn open_permission(&self, which: tabtile_ipc::Permission) {
        self.permissions.borrow_mut().push(which);
    }

    fn spawn_settings(
        &self,
        endpoint: &str,
        _lang: tabtile_core::i18n::Lang,
    ) -> Result<u32, tabtile_core::i18n::Localized<String>> {
        if let Some(e) = &self.spawn_error {
            return Err(tabtile_core::i18n::Localized::render(|_| e.clone()));
        }
        self.spawned.borrow_mut().push(endpoint.to_owned());
        self.running.set(true);
        Ok(4242)
    }

    fn settings_running(&self, _pid: u32) -> bool {
        self.running.get()
    }
}

impl crate::switcher::SwitcherUi for FakeHost {
    fn show_overlay(
        &mut self,
        _m: &tabtile_core::switcher::OverlayModel,
        _icons: &[Option<std::sync::Arc<tabtile_platform::Bitmap>>],
    ) -> Option<u64> {
        self.ui_calls.push("show".into());
        Some(0)
    }

    fn hide_overlay(&mut self) {
        self.ui_calls.push("hide".into());
    }

    fn track_changes(&mut self, _pids: &[u32]) {
        self.ui_calls.push("track".into());
    }

    fn end_session(&mut self) {
        self.ui_calls.push("end".into());
    }

    fn after(&mut self, ms: u32, token: u32) {
        self.ui_calls.push(format!("after({ms},{token})"));
    }

    fn cancel(&mut self, token: u32) {
        self.ui_calls.push(format!("cancel({token})"));
    }

    fn begin_previews(&mut self, session: u64, allowed: bool) {
        self.ui_calls.push(format!("begin({session},{allowed})"));
    }

    fn end_previews(&mut self, session: u64) {
        self.ui_calls.push(format!("end({session})"));
    }
}

impl crate::state::RecordHost for FakeHost {
    fn begin_recording(&mut self, token: u32) -> Result<(), PlatformError> {
        if let Some(e) = &self.record_fail {
            return Err(PlatformError::Os(e.clone()));
        }
        self.recordings.push(token);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn begin_function_recording(&mut self, token: u32) -> Result<(), PlatformError> {
        self.begin_recording(token)
    }

    fn end_recording(&mut self) {
        self.record_ends += 1;
    }
}

impl HotkeyHost for FakeHost {
    /// 切换器正占着的组合注册不上，与系统一致。
    fn register(&mut self, id: u32, sc: &Shortcut) -> Result<(), HotkeyError> {
        if let Some((_, e)) = self.fail.iter().find(|(i, _)| *i == id) {
            return Err(e.clone());
        }
        if self.switcher_triggers.iter().any(|t| t.shortcut == *sc) {
            return Err(HotkeyError::Occupied);
        }
        self.registered.push(id);
        Ok(())
    }

    fn unregister_all(&mut self) {
        self.unregister_calls += 1;
        self.registered.clear();
    }

    fn set_hyper(&mut self, policy: Option<tabtile_platform::HyperPolicy>) -> bool {
        let running = policy.is_none() || !self.hyper_unavailable;
        self.hyper_policies.push(policy);
        running
    }
}

/// 常用的测试窗口状态。
pub fn win(frame: Rect) -> WindowInfo {
    WindowInfo {
        key: 7,
        frame,
        fullscreen: false,
        maximized: false,
        resizable: true,
        app: "app".into(),
    }
}

/// 常用的显示器。
pub fn screen(work: Rect) -> Display {
    Display {
        id: 0,
        frame: work,
        work,
        scale: 1.0,
    }
}

/// 横向排列的测试显示器：左上角 (x, 0)，宽 `w`、高 800，缩放 1。
pub fn display(x: i32, w: i32) -> Display {
    let frame = Rect { x, y: 0, w, h: 800 };
    Display {
        id: x as u64,
        frame,
        work: frame,
        scale: 1.0,
    }
}

/// 按脚本返回快照的切换器平台操作；记录切换、操作与取图标请求。
pub struct FakeSwitcherOps {
    /// `snapshot()` 依次返回的快照；用完后一直返回最后一个。
    pub snaps: RefCell<VecDeque<tabtile_core::switcher::Snapshot>>,
    last: RefCell<tabtile_core::switcher::Snapshot>,
    /// `displays()` 返回的显示器（会话中可改，模拟拔插或重排）。
    pub displays: RefCell<Vec<Display>>,
    pub cursor: Option<usize>,
    /// `screen_capture_allowed()` 的返回值（可在测试中途改，模拟授权或撤权）。
    pub capture_allowed: Cell<bool>,
    /// 为 true 时 `activate()` 记录调用后返回 `Gone`，模拟切换失败。
    pub fail_activate: Cell<bool>,
    /// 权限查询（`allowed`）与取快照（`snapshot`）的顺序记录；可与 `FakeUi::journal` 共用。
    pub journal: Journal,
    calls: RefCell<Vec<String>>,
    icon_requests: RefCell<Vec<Vec<String>>>,
    tab_requests: RefCell<
        Vec<(
            u64,
            tabtile_core::switcher::Browser,
            Vec<tabtile_platform::WindowKey>,
        )>,
    >,
}

impl FakeSwitcherOps {
    /// 一块 1000×800 的显示器、光标在其上。
    pub fn new(snaps: Vec<tabtile_core::switcher::Snapshot>) -> Self {
        FakeSwitcherOps {
            snaps: RefCell::new(snaps.into()),
            last: RefCell::new(tabtile_core::switcher::Snapshot::default()),
            displays: RefCell::new(vec![display(0, 1000)]),
            cursor: Some(0),
            capture_allowed: Cell::new(true),
            fail_activate: Cell::new(false),
            journal: Journal::default(),
            calls: RefCell::new(Vec::new()),
            icon_requests: RefCell::new(Vec::new()),
            tab_requests: RefCell::new(Vec::new()),
        }
    }

    /// 每次标签读取请求的会话号、浏览器与窗口（按请求顺序）。
    pub fn tab_requests(
        &self,
    ) -> Vec<(
        u64,
        tabtile_core::switcher::Browser,
        Vec<tabtile_platform::WindowKey>,
    )> {
        self.tab_requests.borrow().clone()
    }

    /// 切换与操作的调用记录。
    pub fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }

    /// 每次取图标请求里的应用（按请求顺序）。
    pub fn icon_requests(&self) -> Vec<Vec<String>> {
        self.icon_requests.borrow().clone()
    }

    /// 构造一次图标返回：`requested` 为请求的全部应用，`got` 为取到位图的应用。
    pub fn batch(&self, requested: &[&str], got: &[&str]) -> tabtile_platform::IconBatch {
        let bm = std::sync::Arc::new(tabtile_platform::Bitmap {
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 255],
        });
        tabtile_platform::IconBatch {
            requested: requested.iter().map(|s| (*s).to_owned()).collect(),
            icons: got.iter().map(|s| ((*s).to_owned(), bm.clone())).collect(),
        }
    }
}

impl crate::switcher::SwitcherOps for FakeSwitcherOps {
    fn snapshot(&self) -> tabtile_core::switcher::Snapshot {
        self.journal.borrow_mut().push("snapshot".into());
        if let Some(s) = self.snaps.borrow_mut().pop_front() {
            *self.last.borrow_mut() = s;
        }
        self.last.borrow().clone()
    }

    fn displays(&self) -> Vec<Display> {
        self.displays.borrow().clone()
    }

    fn cursor_display(&self) -> Option<usize> {
        self.cursor
    }

    fn activate(&self, item: &tabtile_core::switcher::ItemId) -> Result<(), PlatformError> {
        self.calls.borrow_mut().push(format!("activate({item:?})"));
        if self.fail_activate.get() {
            return Err(PlatformError::Gone);
        }
        Ok(())
    }

    fn raise_behind(
        &self,
        front: tabtile_platform::WindowKey,
        keys: &[tabtile_platform::WindowKey],
    ) {
        self.calls
            .borrow_mut()
            .push(format!("raise_behind({front},{keys:?})"));
    }

    fn perform(
        &self,
        action: tabtile_core::switcher::ActionKey,
        item: &tabtile_core::switcher::ItemId,
    ) -> Result<(), PlatformError> {
        self.calls
            .borrow_mut()
            .push(format!("perform({action:?},{item:?})"));
        Ok(())
    }

    fn request_icons(&self, apps: Vec<(String, String)>) {
        self.icon_requests
            .borrow_mut()
            .push(apps.into_iter().map(|(a, _)| a).collect());
    }

    fn screen_capture_allowed(&self) -> bool {
        self.journal.borrow_mut().push("allowed".into());
        self.capture_allowed.get()
    }

    fn request_tabs(
        &self,
        token: u64,
        browser: tabtile_core::switcher::Browser,
        windows: Vec<tabtile_platform::WindowKey>,
    ) {
        self.tab_requests
            .borrow_mut()
            .push((token, browser, windows));
    }

    fn close_tab(
        &self,
        _token: u64,
        _browser: tabtile_core::switcher::Browser,
        target: tabtile_core::switcher::TabTarget,
    ) {
        self.calls
            .borrow_mut()
            .push(format!("close_tab({},{})", target.window, target.id.0));
    }

    fn switch_tab(
        &self,
        _token: u64,
        _browser: tabtile_core::switcher::Browser,
        tab: tabtile_core::switcher::TabRef,
        select: bool,
    ) {
        self.calls
            .borrow_mut()
            .push(format!("switch_tab({},{},{select})", tab.window, tab.id.0));
    }
}

/// 记录浮层与会话控制调用的切换器界面。
#[derive(Default)]
pub struct FakeUi {
    /// 调用记录：`show`、`hide`、`track`、`end`、`after(ms,token)`、`cancel(token)`。
    pub calls: Vec<String>,
    /// 每次显示的浮层内容。
    pub shown: Vec<tabtile_core::switcher::OverlayModel>,
    /// 每次 `track_changes` 的 pid（升序）。
    pub tracked: Vec<Vec<u32>>,
    /// 为 true 时 `show_overlay` 返回失败。
    pub fail_show: bool,
    /// 预览开始与结束（`begin(会话,是否允许)`、`end(会话)`）的顺序记录；可与平台替身共用。
    pub journal: Journal,
    /// `show_overlay` 依次返回的可见时刻；用完后返回 0。
    pub(crate) frame_times: VecDeque<u64>,
}

impl FakeUi {
    /// 让之后的一次 `show_overlay` 返回可见时刻 `t`（按入队顺序）。
    pub fn push_frame_time(&mut self, t: u64) {
        self.frame_times.push_back(t);
    }
}

impl crate::switcher::SwitcherUi for FakeUi {
    fn show_overlay(
        &mut self,
        m: &tabtile_core::switcher::OverlayModel,
        _icons: &[Option<std::sync::Arc<tabtile_platform::Bitmap>>],
    ) -> Option<u64> {
        self.calls.push("show".into());
        if self.fail_show {
            return None;
        }
        self.shown.push(m.clone());
        Some(self.frame_times.pop_front().unwrap_or(0))
    }

    fn hide_overlay(&mut self) {
        self.calls.push("hide".into());
    }

    fn track_changes(&mut self, pids: &[u32]) {
        self.calls.push("track".into());
        let mut p = pids.to_vec();
        p.sort_unstable();
        self.tracked.push(p);
    }

    fn end_session(&mut self) {
        self.calls.push("end".into());
    }

    fn after(&mut self, ms: u32, token: u32) {
        self.calls.push(format!("after({ms},{token})"));
    }

    fn cancel(&mut self, token: u32) {
        self.calls.push(format!("cancel({token})"));
    }

    fn begin_previews(&mut self, session: u64, allowed: bool) {
        self.journal
            .borrow_mut()
            .push(format!("begin({session},{allowed})"));
    }

    fn end_previews(&mut self, session: u64) {
        self.journal.borrow_mut().push(format!("end({session})"));
    }
}
