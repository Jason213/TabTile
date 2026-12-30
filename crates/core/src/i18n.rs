//! 界面语言与系统首选语言的匹配。

use serde::{Deserialize, Serialize};

use crate::config::Language;

/// 实际显示的界面语言；旧消息缺少语言字段时默认中文。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    #[default]
    Zh,
    En,
}

/// 根据配置偏好 `pref` 与系统按优先级排列的语言标签 `preferred` 返回界面语言。
/// 跟随系统时只匹配首项的 `zh` 前缀；无首选语言或首项不匹配时返回英文。
pub fn resolve(pref: Language, preferred: &[String]) -> Lang {
    match pref {
        Language::ZhHans => Lang::Zh,
        Language::En => Lang::En,
        Language::System => {
            let prefix = preferred.first().and_then(|tag| tag.get(..2));
            if prefix.is_some_and(|s| s.eq_ignore_ascii_case("zh")) {
                Lang::Zh
            } else {
                Lang::En
            }
        }
    }
}

/// 同一段程序文字的中、英文版本。配置数据、路径和系统返回的详情保持原值。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Localized<T> {
    pub zh: T,
    pub en: T,
}

impl<T> Localized<T> {
    /// 用相同的原始参数生成两种文字，供界面与中文日志分别读取。
    pub fn render(f: impl Fn(Lang) -> T) -> Self {
        Self {
            zh: f(Lang::Zh),
            en: f(Lang::En),
        }
    }

    /// 返回指定界面语言的版本。
    pub fn get(&self, lang: Lang) -> &T {
        match lang {
            Lang::Zh => &self.zh,
            Lang::En => &self.en,
        }
    }
}

/// 静态文案必须同时提供两种译文。
pub type Label = Localized<&'static str>;
impl Label {
    /// 返回静态译文，供菜单、浮层及平台错误共用。
    pub const fn text(self, lang: Lang) -> &'static str {
        match lang {
            Lang::Zh => self.zh,
            Lang::En => self.en,
        }
    }
}

macro_rules! labels {
    ($($name:ident => $zh:literal, $en:literal;)+) => {
        $(pub const $name: Label = Label { zh: $zh, en: $en };)+
        #[cfg(test)]
        const LABELS: &[(&str,&str)] = &[$(($zh,$en)),+];
    };
}

labels! {
    FIELD_APPS => "应用范围", "Apps";
    FIELD_SCREENS => "屏幕范围", "Displays";
    FIELD_DESKTOPS => "桌面范围", "Desktops";
    FIELD_MINIMIZED => "最小化窗口", "Minimized windows";
    FIELD_HIDDEN => "隐藏的应用", "Hidden apps";
    FIELD_FULLSCREEN => "全屏窗口", "Full-screen windows";
    FIELD_WINDOWLESS => "没有窗口的应用", "Apps without windows";
    FIELD_ORDER => "排序", "Sort by";
    FIELD_STYLE => "样式", "Style";
    FIELD_RELEASE => "松开按住键时", "On modifier release";
    VERSION_MISMATCH => "设置程序与 TabTile 版本不一致，请重新安装。", "Settings and TabTile are different versions. Reinstall TabTile.";
    REOPEN_PROMPT => "TabTile 已更新，但旧版本还在运行。退出并重新打开后，就能使用设置。", "TabTile was updated, but the old version is still running. Quit and reopen it to use Settings.";
    REOPENING => "正在重新打开 TabTile…", "Reopening TabTile…";
    REOPEN_QUIT_FAILED => "旧版本没有退出。请关闭此窗口，在“活动监视器”里退出 TabTile，再重新打开。", "The old version did not quit. Close this window, quit TabTile in Activity Monitor, then open it again.";
    REOPEN_LAUNCH_FAILED => "旧版本已退出，但没能打开新版本。请关闭此窗口，再从“应用程序”里打开 TabTile。", "The old version quit, but the new one did not open. Close this window, then open TabTile from Applications.";
    APP_UNKNOWN => "无法识别这个应用。", "Could not identify this app.";
    APP_LISTED => "这个应用已在列表中。", "This app is already listed.";
    NEXT_SCREEN => "下一块显示器", "Next display";
    PREVIOUS_SCREEN => "上一块显示器", "Previous display";
    SPECIFIC_SCREEN => "指定的显示器", "Selected display";
    ESTIMATED_PREVIEW => "示意（未取到显示器尺寸）", "Approximate preview (display size unavailable)";
    APPLIED_IMMEDIATELY => "修改即时生效", "Changes take effect immediately";
    PAUSED_BANNER => "已暂停全部快捷键，恢复后才会生效。", "All shortcuts are paused. Resume them to apply changes.";
    AX_BANNER => "未获得辅助功能权限，快捷键不会生效。", "Grant Accessibility permission to enable shortcuts.";
    LOGIN_APPROVAL => "需要在“系统设置 › 通用 › 登录项”中允许 TabTile。", "Allow TabTile in System Settings › General › Login Items.";
    GRANTED => "已授权", "Granted";
    UPDATE_OFF => "已关闭自动检查", "Automatic checks are off";
    UPDATE_NEVER => "尚未检查", "Not checked yet";
    AGO_JUST_NOW => "刚刚", "just now";
    NOT_GRANTED => "未授权", "Not granted";
    APPLICATIONS => "应用程序", "Applications";
    POSITION_TOP => "上", "Top";
    POSITION_BOTTOM => "下", "Bottom";
    POSITION_LEFT => "左", "Left";
    POSITION_RIGHT => "右", "Right";
    CUSTOM_ORIGIN => "自定义原点", "Custom origin";
    CURRENT_SCREEN => "当前显示器", "Current display";
    KEEP_WIDTH => "保持原宽", "Keep width";
    KEEP_HEIGHT => "保持原高", "Keep height";
    NOT_RUNNING => "TabTile 未在运行。", "TabTile is not running.";
    READING_SETTINGS => "正在读取设置…", "Loading settings…";
    WAIT_FOR_OPERATION => "请等待当前操作完成。", "Wait for the current operation to finish.";
    INVALID_GAP => "间隙须为不小于 0 的数字。", "Enter a window gap of zero or greater.";
    UNASSIGNED => "未设置", "Unassigned";
    INVALID_ORIGIN => "原点 X、Y 须为数字。", "Enter numbers for both origin coordinates.";
    INVALID_DISPLAY_NUMBER => "显示器序号须为正整数。", "Enter a positive whole number for the display.";
    NAME_REQUIRED => "请输入名称。", "Enter a name.";
    INVALID_DIMENSIONS => "宽高必须大于零，或留空。", "Enter positive dimensions or leave them blank.";
    WIDTH => "宽度", "width";
    HEIGHT => "高度", "height";
    KEEP_CURRENT_WIDTH => "保持当前宽度", "Keep current width";
    KEEP_CURRENT_HEIGHT => "保持当前高度", "Keep current height";
    POSITIVE_NUMBER => "须为大于零的数字", "Enter a positive number";
    SCOPE_ALL => "全部", "All";
    SCOPE_CURRENT_APP => "当前应用", "Current app";
    SCOPE_OTHER_APPS => "除当前应用外", "Other apps";
    SCOPE_SWITCHER_DISPLAY => "切换器所在屏幕", "Switcher display";
    SCOPE_CURRENT_DESKTOP => "当前桌面", "Current desktop";
    PLACE_SHOW => "显示", "Show";
    PLACE_END => "排在末尾", "Show last";
    PLACE_HIDE => "不显示", "Hide";
    ORDER_RECENT => "最近使用优先", "Recently used";
    ORDER_CREATED => "最近创建优先", "Recently created";
    ORDER_NAME => "按名称", "Name";
    STYLE_ICONS => "应用图标", "App icons";
    STYLE_THUMBNAILS => "缩略图", "Thumbnails";
    STYLE_LIST => "标题列表", "Title list";
    RELEASE_SWITCH => "切换到选中窗口", "Switch to selected window";
    RELEASE_KEEP => "保持切换器打开", "Keep switcher open";
    NO_OPTION => "选项不存在", "Option no longer available";
    KEEP_ONE_SET => "至少保留一套切换快捷键。", "Keep at least one switcher shortcut set.";
    INVALID_DELAY => "显示延迟须为 0 到 2000 毫秒。", "Enter a delay from 0 to 2000 ms.";
    ACTIVE_EXPORT => "不能导出到正在使用的配置文件，请另选位置。", "Choose a different file. This configuration is in use.";
    FINDER => "访达", "Finder";
    DOWNLOADS => "下载", "Downloads";
    NOTES => "备忘录", "Notes";
    MEETING_NOTES => "会议记录", "Meeting Notes";
    SAFARI => "Safari 浏览器", "Safari";
    FAVORITES => "个人收藏", "Favorites";
    FILE_EXPLORER => "文件资源管理器", "File Explorer";
    DOCUMENTS => "文档", "Documents";
    NOTEPAD => "记事本", "Notepad";
    EDGE => "Microsoft Edge", "Microsoft Edge";
    NEW_TAB => "新标签页", "New tab";
    WINDOWLESS_ACTION => "没有窗口的应用不支持该操作", "This action requires a window";
    UNSUPPORTED_ACTION => "该窗口不支持这个操作", "This window does not support that action";
    NO_CLOSE_BUTTON => "该窗口没有关闭按钮", "This window has no close button";
    NO_WINDOWLESS_WIN => "Windows 上没有无窗口应用项", "Windows has no entries for apps without windows";
    NO_HIDE_WIN => "Windows 不支持隐藏应用", "Windows cannot hide an app";
    WAIT_MODIFIERS => "等待松开修饰键", "waiting for modifier keys to be released";
    EXIT_FULLSCREEN => "退出全屏", "exiting full screen";
    FOREGROUND => "切换前台", "bringing the window to the foreground";
    SEPARATOR => "；", "; ";
    MAC_SETTINGS => "设置…", "Settings…";
    WIN_SETTINGS => "设置(&S)…", "&Settings…";
    AX_REQUIRED => "需要辅助功能权限（系统设置 › 隐私与安全性 › 辅助功能）", "Accessibility permission required (System Settings › Privacy & Security › Accessibility)";
    CUSTOM => "自定义", "Custom";
    RESUME => "恢复全部快捷键", "Resume All Shortcuts";
    PAUSE => "暂停全部快捷键", "Pause All Shortcuts";
    CAPTURE_REQUIRED => "缩略图需要屏幕录制权限…授权后请重新打开 TabTile", "Thumbnails require Screen Recording permission… Reopen TabTile after granting access";
    LOG_FOLDER => "打开日志目录", "Open Log Folder";
    ABOUT => "关于 TabTile", "About TabTile";
    QUIT => "退出 TabTile", "Quit TabTile";
    FULL_SCREEN => "全屏", "Full Screen";
    MINIMIZED => "最小化", "Minimized";
    HIDDEN => "已隐藏", "Hidden";
    OTHER_DESKTOP => "其他桌面", "Other Desktop";
    WIN_HINT => "W 关闭  M 最小化  F 最大化  Q 退出", "W Close  M Minimize  F Maximize  Q Quit";
    MAC_HINT => "W 关闭  M 最小化  F 全屏  Q 退出  H 隐藏", "W Close  M Minimize  F Full Screen  Q Quit  H Hide";
    NO_WINDOWS => "没有窗口", "No windows";
    NEW_SET => "新的一套切换快捷键", "New Switcher Shortcut Set";
    NO_TARGET => "目标不存在", "The shortcut target no longer exists";
    SET_REQUIRES_KEY => "切换器每套必须有组合键", "Each switcher set needs a shortcut";
    HYPER_NOT_FOR_SWITCHER => "切换器组合键不支持 Hyper Key", "Switcher shortcuts can't use the Hyper Key";
    HYPER_KEY => "Hyper Key", "Hyper Key";
    HYPER_OFF => "关闭", "Off";
    HYPER_CAPS => "大写锁定", "Caps Lock";
    HYPER_RCMD => "右 ⌘", "Right ⌘";
    HYPER_RALT => "右 ⌥", "Right ⌥";
    HYPER_RCTRL_MAC => "右 ⌃", "Right ⌃";
    HYPER_RCTRL_WIN => "右 Ctrl", "Right Ctrl";
    HYPER_RSHIFT_MAC => "右 ⇧", "Right ⇧";
    HYPER_RSHIFT_WIN => "右 Shift", "Right Shift";
    HYPER_LCMD => "左 ⌘", "Left ⌘";
    HYPER_LWIN => "左 Win", "Left Win";
    HYPER_LALT_MAC => "左 ⌥", "Left ⌥";
    HYPER_LALT_WIN => "左 Alt", "Left Alt";
    HYPER_LCTRL_MAC => "左 ⌃", "Left ⌃";
    HYPER_LCTRL_WIN => "左 Ctrl", "Left Ctrl";
    HYPER_LSHIFT_MAC => "左 ⇧", "Left ⇧";
    HYPER_LSHIFT_WIN => "左 Shift", "Left Shift";
    HYPER_STATUS => "状态", "Status";
    HYPER_ACTIVE => "已启用", "Active";
    HYPER_INACTIVE => "未生效", "Not active";
    HYPER_NO_AX => "缺少辅助功能权限", "Accessibility permission is missing";
    HYPER_PAUSED => "TabTile 已暂停", "TabTile is paused";
    HYPER_MAPPING_LOST => "键位映射被其他软件改掉。在菜单里先选“暂停全部快捷键”，再选“恢复全部快捷键”，或重新打开 TabTile，即可重新写入", "Another app changed the key mapping. Choose Pause All Shortcuts and then Resume All Shortcuts from the menu, or reopen TabTile, to write it again.";
    HYPER_HOOK_DOWN => "键盘钩子未运行", "The keyboard hook isn't running";
    HYPER_TAP => "单独按下", "Pressed alone";
    HYPER_TAP_CAPS => "保留大写锁定功能", "Keep Caps Lock";
    HYPER_TAP_NOTHING => "不执行任何操作", "Do nothing";
    HYPER_RELAY => "中转键", "Relay key";
    HYPER_RELAY_NOTE => "Hyper Key 先映射成这个功能键，再由 TabTile 识别。其他 Hyper 工具也用功能键中转时，选一个它不用的键。", "Hyper Key is first remapped to this function key, then recognized by TabTile. If another Hyper tool also relays through a function key, pick one it doesn't use.";
    HYPER_CONVERT_ALL => "全部转换", "Convert all";
    HYPER_CONVERT_SKIP => "暂不转换", "Not now";
    HYPER_REVERT_PROMPT => "把 ✦ 快捷键换回开启前的样子？", "Change the ✦ shortcuts back to what they were before?";
    HYPER_REVERT => "换回", "Change back";
    HYPER_KEEP => "保持不变", "Keep as is";
    LIST_JOIN => "、", ", ";
    OCCUPIED => "已被系统或其他程序占用", "Already in use by the system or another app";
    UNSUPPORTED_KEY => "不支持的按键", "Unsupported key";
    ELEVATED_WINDOW => "无法调整以管理员身份运行的窗口", "Cannot arrange a window running as administrator";
    SETTINGS_ALREADY_OPEN => "设置窗口已打开", "Settings is already open";
    UNKNOWN_SHORTCUT => "无法识别的组合键", "Unrecognized shortcut";
    NO_CHANNEL => "设置通道不可用", "The settings connection is unavailable";
    RESUME_TO_RECORD => "请先恢复全部快捷键再录制。", "Resume all shortcuts before recording.";
    DISABLED_TO_RECORD => "快捷键当前未启用，无法检查冲突。", "Shortcuts are disabled. Cannot check for conflicts.";
    WIN_MODIFIER => "至少要包含 Ctrl、Alt 或 Win", "Include Ctrl, Alt, or Win";
    MAC_MODIFIER => "至少要包含 ⌃、⌥ 或 ⌘", "Include ⌃, ⌥, or ⌘";
    AX_DENIED => "未获得辅助功能权限", "Accessibility permission has not been granted";
    ACCESS_DENIED => "系统拒绝访问该窗口", "The system denied access to the window";
    WINDOW_GONE => "窗口已不存在或无法读取", "The window is gone or cannot be read";
    CMDTAB_OFF_FAILED => "无法关闭系统 ⌘Tab，未接管", "Could not disable the system ⌘Tab shortcut";
    CMDTAB_SAVE_FAILED => "无法写入 cmdtab.json，未接管系统 ⌘Tab", "Could not save cmdtab.json. The system still handles ⌘Tab";
    HOOK_FAILED => "键盘钩子或其健康检查无法启动，切换器未启用", "The keyboard hook or its health check could not start. The switcher is off";
    RECORD_HOOK_FAILED => "键盘钩子不可用，无法录制", "The keyboard hook is unavailable. Cannot record a shortcut";
    RECORD_EVENT_FAILED => "创建录制事件源失败", "Could not create the shortcut recording event source";
    NO_RUN_LOOP => "取不到主运行循环", "The main run loop is unavailable";
    UNRESPONSIVE => "该窗口无响应，暂时无法调整", "The window is not responding and cannot be arranged right now";
    CANNOT_EXIT_FULLSCREEN => "该窗口的全屏无法由 TabTile 退出", "TabTile cannot exit full screen for this window";
    CANNOT_FOREGROUND => "无法把该窗口切到前台", "Cannot bring this window to the foreground";
    NOT_OBJECT => "不是对象", "is not an object";
    SET_DEFAULT => "改用该套的默认值", "using this set’s defaults";
    IGNORED => "已忽略", "ignored";
    SHIFT_DRAG => "只用 Shift 时，按住 Shift 移动鼠标就会拖动窗口。", "Using Shift alone also drags windows when you move the mouse with Shift held.";
    WIN_DRAG => "只用 Win 时，松开会弹出开始菜单。", "Using Win alone opens Start when you release it.";
    NO_MODS => "至少选择一个修饰键。", "Choose at least one modifier key.";
    SAME_MODS => "移动与调整大小的修饰键不能相同。", "Choose different modifiers for moving and resizing.";
    BAD_ROOT => "配置文件顶层不是对象", "The configuration must be a JSON object";
    EMPTY_SETS => "switcher.sets 为空，使用默认的几套", "switcher.sets is empty. Using the default sets.";
    ACTION_LEFT_HALF => "左半", "Left Half";
    ACTION_RIGHT_HALF => "右半", "Right Half";
    ACTION_TOP_HALF => "上半", "Top Half";
    ACTION_BOTTOM_HALF => "下半", "Bottom Half";
    ACTION_CENTER_HALF => "居中半屏", "Center Half";
    ACTION_TOP_LEFT => "左上", "Top Left";
    ACTION_TOP_RIGHT => "右上", "Top Right";
    ACTION_BOTTOM_LEFT => "左下", "Bottom Left";
    ACTION_BOTTOM_RIGHT => "右下", "Bottom Right";
    ACTION_FIRST_THIRD => "第一个三分之一", "First Third";
    ACTION_CENTER_THIRD => "中间三分之一", "Center Third";
    ACTION_LAST_THIRD => "最后三分之一", "Last Third";
    ACTION_FIRST_TWO_THIRDS => "前三分之二", "First Two Thirds";
    ACTION_CENTER_TWO_THIRDS => "中间三分之二", "Center Two Thirds";
    ACTION_LAST_TWO_THIRDS => "后三分之二", "Last Two Thirds";
    ACTION_FIRST_FOURTH => "第一个四分之一", "First Fourth";
    ACTION_SECOND_FOURTH => "第二个四分之一", "Second Fourth";
    ACTION_THIRD_FOURTH => "第三个四分之一", "Third Fourth";
    ACTION_LAST_FOURTH => "最后一个四分之一", "Last Fourth";
    ACTION_FIRST_THREE_FOURTHS => "前四分之三", "First Three Fourths";
    ACTION_LAST_THREE_FOURTHS => "后四分之三", "Last Three Fourths";
    ACTION_TOP_LEFT_SIXTH => "上排左", "Top Left Sixth";
    ACTION_TOP_CENTER_SIXTH => "上排中", "Top Center Sixth";
    ACTION_TOP_RIGHT_SIXTH => "上排右", "Top Right Sixth";
    ACTION_BOTTOM_LEFT_SIXTH => "下排左", "Bottom Left Sixth";
    ACTION_BOTTOM_CENTER_SIXTH => "下排中", "Bottom Center Sixth";
    ACTION_BOTTOM_RIGHT_SIXTH => "下排右", "Bottom Right Sixth";
    ACTION_MAXIMIZE => "最大化", "Maximize";
    ACTION_ALMOST_MAXIMIZE => "接近最大化", "Almost Maximize";
    ACTION_MAXIMIZE_HEIGHT => "只拉满高度", "Maximize Height";
    ACTION_CENTER => "居中", "Center";
    ACTION_RESTORE => "恢复", "Restore";
    ACTION_LARGER => "放大", "Larger";
    ACTION_SMALLER => "缩小", "Smaller";
    ACTION_MOVE_LEFT => "贴左", "Move to Left Edge";
    ACTION_MOVE_RIGHT => "贴右", "Move to Right Edge";
    ACTION_MOVE_UP => "贴上", "Move to Top Edge";
    ACTION_MOVE_DOWN => "贴下", "Move to Bottom Edge";
    ACTION_NEXT_DISPLAY => "移到下一块显示器", "Next Display";
    ACTION_PREVIOUS_DISPLAY => "移到上一块显示器", "Previous Display";
    CATEGORY_HALVES => "半屏", "Halves";
    CATEGORY_CORNERS => "四角", "Corners";
    CATEGORY_THIRDS => "三分", "Thirds";
    CATEGORY_FOURTHS => "四分", "Fourths";
    CATEGORY_SIXTHS => "六分", "Sixths";
    CATEGORY_MAXIMIZE => "最大化", "Maximize";
    CATEGORY_CENTER_RESTORE => "居中与恢复", "Center and Restore";
    CATEGORY_SIZE => "缩放", "Size";
    CATEGORY_EDGES => "贴边", "Edges";
    CATEGORY_DISPLAYS => "显示器", "Displays";
    TABS_HINT => "选择  Enter 切换  W 关闭标签页  Esc 取消", "Select  Enter Switch  W Close tab  Esc Cancel";
    TABS_SELECT_HINT => "选择", "Select";
    TABS_WINDOW_HINT => "切换窗口  Enter 切换  W 关闭标签页  Esc 取消", "Switch window  Enter Switch  W Close tab  Esc Cancel";
    FALLBACK_HINT => "选择  Enter 切换窗口  Esc 取消", "Select  Enter Switch window  Esc Cancel";
    TABS_UNAVAILABLE => "无法读取标签页，本次只切换窗口。", "Tabs unavailable. Switching windows only.";
    TABS_PARTIAL => "部分标签页不可用", "Some tabs are unavailable.";
    CONFIRM_ACTIVE_TAB => "再按 W 关闭当前标签页", "Press W again to close the active tab";
    CONFIRM_WINDOW_TAB => "再按 W 关闭此标签页和所在窗口", "Press W again to close this tab and its window";
    CONFIRM_FINAL_TAB => "再按 W 关闭最后一个标签页和窗口", "Press W again to close the last tab and window";
    TAB_CLOSING => "正在关闭标签页…", "Closing tab…";
    TAB_CLOSE_FAILED => "未能关闭标签页，请在浏览器中检查。", "Couldn’t close the tab. Check the browser.";
    TAB_CLOSE_UNAVAILABLE => "这一项不能在这里关闭，请切过去后在浏览器中关闭。", "This item can’t be closed here. Switch to it and close it in the browser.";
    TABS_CHANGED => "标签页已变化，未关闭。请重新选择。", "Tabs changed. Nothing closed. Select again.";
    CURRENT_WINDOW => "当前窗口", "Current window";
    TAB_ACTIVE => "当前", "Active";
    ONE_TAB => "1 个标签页", "1 tab";
    UNNAMED_GROUP => "未命名分组", "Unnamed group";
}

// 将参数显式传给两个格式串，任一译文漏参、错用占位符都会编译失败。
macro_rules! messages {
    ($($name:ident($($arg:ident: $ty:ty),+) => $zh:literal, $en:literal;)+) => {
        #[cfg(test)]
        const MESSAGES: &[(&str,&str)] = &[$(($zh,$en)),+];
        impl Lang {
            $(#[doc = concat!("按当前语言格式化：", $zh)]
            pub fn $name(self, $($arg: $ty),+) -> String {
                match self {
                    Lang::Zh => format!($zh, $($arg = $arg),+),
                    Lang::En => format!($en, $($arg = $arg),+),
                }
            })+
        }
    };
}

messages! {
    display_number(n: usize) => "第 {n} 块显示器", "Display {n}";
    appears_on(target: &str) => "实际出现在{target}", "Appears on: {target}";
    set_name(n: usize) => "第 {n} 套", "Set {n}";
    size_percent(dim: &str, percent: f64) => "= 可用区域{dim}的 {percent}%", "= {percent}% of available {dim}";
    invalid_import_json(reason: impl std::fmt::Display) => "不是有效的 JSON：{reason}", "Invalid JSON: {reason}";
    layout_count(n: usize) => "布局快捷键 {n} 个", "Layout shortcuts: {n}";
    custom_count(n: usize) => "自定义尺寸 {n} 个", "Custom sizes: {n}";
    display_count(n: usize) => "显示器快捷键 {n} 个", "Display shortcuts: {n}";
    set_count(n: usize) => "切换快捷键 {n} 套", "Switcher sets: {n}";
    exception_count(n: usize) => "例外应用 {n} 个", "Switcher exceptions: {n}";
    ignored_count(n: usize) => "布局忽略应用 {n} 个", "Layout exceptions: {n}";
    hover_ignored_count(n: usize) => "悬停聚焦忽略应用 {n} 个", "Focus follows mouse exceptions: {n}";
    foreign_app(id: &str) => "这个应用标识可能属于另一个平台：{id}", "This app ID may belong to another platform: {id}";
    export_failed(reason: impl std::fmt::Display) => "无法导出：{reason}", "Cannot export: {reason}";
    quit_prompt(app: &str) => "再按 Q 退出「{app}」", "Press Q again to quit “{app}”";
    update_menu(v: &str) => "发现新版本 {v}，前往下载…", "Update available: {v}…";
    update_notice(v: &str) => "发现新版本 {v}，点击前往下载。", "TabTile {v} is available. Click to download.";
    update_install_menu(v: &str) => "发现新版本 {v}，安装更新…", "Install update {v}…";
    update_install_notice(v: &str) => "发现新版本 {v}，点击更新。", "TabTile {v} is available. Click to update.";
    update_skipped(v: &str) => "已跳过 {v}", "Skipped version {v}";
    update_latest(ago: &str) => "已是最新版本（上次检查：{ago}）", "You're up to date (last checked {ago})";
    update_found(v: &str) => "发现新版本 {v}", "Version {v} is available";
    ago_minutes(n: u64) => "{n} 分钟前", "{n}m ago";
    ago_hours(n: u64) => "{n} 小时前", "{n}h ago";
    ago_days(n: u64) => "{n} 天前", "{n}d ago";
    record_taken(key: &str, owner: &str) => "{key} 已用于「{owner}」，没有保存", "{key} is already used by “{owner}”, so it wasn't saved";
    duplicate(owner: &str) => "与「{owner}」重复", "Conflicts with “{owner}”";
    conflicts_count(count: usize) => "未生效的快捷键（{count}）", "Inactive Shortcuts ({count})";
    conflict_item(name: &str, key: &str, reason: &str) => "{name}：{key} — {reason}", "{name}: {key} — {reason}";
    custom_name(n: usize) => "自定义 {n}", "Custom {n}";
    display_name(n: usize) => "移到第 {n} 块显示器", "Move to Display {n}";
    open_failed(reason: impl std::fmt::Display) => "无法打开设置：{reason}", "Cannot open settings: {reason}";
    save_failed(reason: impl std::fmt::Display) => "配置已生效，但保存失败：{reason}", "Settings applied, but could not be saved: {reason}";
    import_failed(reason: &str) => "无法导入：{reason}", "Cannot import: {reason}";
    backup_failed(reason: impl std::fmt::Display) => "无法备份当前配置，已取消导入：{reason}", "Cannot back up the current configuration. Import cancelled: {reason}";
    login_failed(reason: &str) => "无法更改登录时启动：{reason}", "Cannot change the login item: {reason}";
    record_failed(reason: &str) => "无法开始录制：{reason}", "Cannot start recording: {reason}";
    unreadable_save(reason: impl std::fmt::Display) => "无法备份无法读取的原配置，未保存：{reason}", "Cannot back up the unreadable configuration. Changes were not saved: {reason}";
    unreadable_before(reason: &str) => "配置文件无法读取（{reason}），当前使用默认设置；修改设置时会先把原文件备份为同目录下的 .unreadable 文件。", "Cannot read the configuration ({reason}). Using defaults. The original will be backed up to a .unreadable file before saving changes.";
    unreadable_after(reason: &str, path: impl std::fmt::Display) => "配置文件无法读取（{reason}），当前使用默认设置；原文件已备份为 {path}。", "Cannot read the configuration ({reason}). Using defaults. Original backed up to {path}.";
    path_error(path: impl std::fmt::Display, reason: impl std::fmt::Display) => "{path}：{reason}", "{path}: {reason}";
    unknown_login(n: impl std::fmt::Display) => "未知的登录项状态 {n}", "Unknown login item status {n}";
    system_error(reason: &str) => "系统错误：{reason}", "System error: {reason}";
    timeout(operation: &str) => "{operation}超时", "Timed out: {operation}";
    altgr_char(layout: usize, ch: &str) => "键盘布局 {layout:04X} 中会输入「{ch}」", "Types “{ch}” on keyboard layout {layout:04X}";
    altgr_dead(layout: usize) => "键盘布局 {layout:04X} 中是死键", "Dead key on keyboard layout {layout:04X}";
    invalid_fallback(path: &str, value: impl std::fmt::Display) => "{path} 取值无效（{value}），使用默认值", "Invalid {path} ({value}). Using the default.";
    invalid_default(path: &str, value: impl std::fmt::Display, fallback: &str) => "{path} 取值无效（{value}），使用 {fallback}", "Invalid {path} ({value}). Using {fallback}.";
    invalid_as(path: &str, value: impl std::fmt::Display, fallback: &str) => "{path} 取值无效（{value}），按 {fallback} 处理", "Invalid {path} ({value}). Using {fallback}.";
    not_object_default(path: &str) => "{path} 不是对象，使用默认值", "{path} is not an object. Using defaults.";
    not_array_ignored(path: &str) => "{path} 不是数组，已忽略", "{path} is not an array. Ignored.";
    bad_delay(value: impl std::fmt::Display, max: u64) => "switcher.show_delay_ms 取值无效（{value}，应为 0～{max}），使用 0", "Invalid switcher.show_delay_ms ({value}, expected 0–{max}). Using 0.";
    set_not_array(path: &str) => "{path} 不是数组，使用默认的几套", "{path} is not an array. Using the default sets.";
    bad_set(path: &str, reason: &str, action: &str) => "{path}：{reason}，{action}", "{path}: {reason}; {action}.";
    modifier_required(key: &str) => "快捷键「{key}」需要 Shift 以外的修饰键", "Shortcut “{key}” needs a modifier other than Shift";
    shortcut_not_string(value: impl std::fmt::Display) => "快捷键不是字符串（{value}）", "shortcut is not a string ({value})";
    not_string(value: impl std::fmt::Display) => "不是字符串（{value}）", "not a string ({value})";
    exceptions_not_array(path: &str) => "{path} 不是数组，使用默认例外", "{path} is not an array. Using default exceptions.";
    object_ignored(path: &str) => "{path} 不是对象，已忽略", "{path} is not an object. Ignored.";
    app_missing(path: &str) => "{path} 缺少 app，已忽略", "{path} has no app. Ignored.";
    bad_json(reason: impl std::fmt::Display) => "配置文件不是合法 JSON：{reason}", "Invalid configuration JSON: {reason}";
    unsupported_version(n: u64) => "不支持的配置版本 {n}", "Unsupported configuration version {n}";
    bad_drag(reason: &str) => "mouse_drag 两组修饰键无效（{reason}），使用默认值", "Invalid mouse_drag modifiers ({reason}). Using defaults.";
    bad_bindings(path: &str) => "{path} 不是对象，使用默认快捷键", "{path} is not an object. Using default shortcuts.";
    unknown_action(name: &str) => "bindings 中未知的动作「{name}」，已忽略", "Unknown action “{name}” in bindings. Ignored.";
    bad_binding(name: &str, reason: &str) => "bindings.{name}：{reason}，使用默认值", "bindings.{name}: {reason}. Using the default.";
    bad_display_shortcut(n: usize, reason: &str) => "display_shortcuts 第 {n} 项：{reason}，视为未绑定", "display_shortcuts item {n}: {reason}. Treated as unbound.";
    bad_custom(n: usize, reason: &str) => "custom_sizes 第 {n} 项{reason}，已丢弃", "custom_sizes entry {n}: {reason}. Entry discarded.";
    custom_key(n: usize, reason: &str) => "custom_sizes 第 {n} 项的快捷键无效：{reason}，不绑定", "Invalid shortcut for custom_sizes entry {n}: {reason}. Left unassigned.";
    bad_hyper_converted(n: usize) => "hyper.converted 第 {n} 项无效，已丢弃", "hyper.converted entry {n} is invalid. Entry discarded.";
    custom_key_type(n: usize, value: impl std::fmt::Display) => "custom_sizes 第 {n} 项的快捷键不是字符串（{value}），不绑定", "Shortcut for custom_sizes entry {n} is not a string ({value}). Left unassigned.";
    bad_dim(key: &str, value: impl std::fmt::Display) => "的 {key} 不是正数（{value}）", "{key} must be a positive number ({value})";
    bad_field(key: &str, value: impl std::fmt::Display) => "的 {key} 取值无效（{value}）", "invalid {key} ({value})";
    ignored_app_type(path: &str, value: impl std::fmt::Display) => "{path} 中的 {value} 不是字符串，已忽略", "Ignored non-string entry in {path}: {value}";
    read_failed(path: impl std::fmt::Display, reason: impl std::fmt::Display) => "无法读取配置文件 {path}：{reason}", "Cannot read configuration file {path}: {reason}";
    non_modifier(text: &str, key: &str) => "「{text}」含有不是修饰键的「{key}」", "“{text}” contains a non-modifier key: “{key}”";
    unknown_key(key: &str) => "未知按键「{key}」", "Unknown key “{key}”";
    multiple_keys(text: &str) => "「{text}」包含多个主键", "“{text}” contains more than one main key";
    duplicate_mod(text: &str, part: &str) => "「{text}」重复了修饰键「{part}」", "“{text}” repeats modifier “{part}”";
    missing_key(text: &str) => "「{text}」缺少主键", "“{text}” has no main key";
    tabs_heading(app: &str) => "{app} 标签页", "{app} tabs";
    tab_window(n: usize) => "窗口 {n}", "Window {n}";
    tab_count(n: usize) => "{n} 个标签页", "{n} tabs";
    untitled_tab(n: usize) => "标签页 {n}", "Tab {n}";
    hyper_desc(key: &str, mods: &str) => "{key} 发送 {mods}，在快捷键中显示为 ✦。", "{key} sends {mods}, shown as ✦ in shortcuts.";
    hyper_modifier_desc(key: &str, mods: &str) => "{key} 发送 {mods}，在快捷键中显示为 ✦。它不再当普通修饰键用，平时的组合键请改按另一侧的同名键。", "{key} sends {mods}, shown as ✦ in shortcuts. It no longer works as a regular modifier; use the same key on the other side for your usual shortcuts.";
    hyper_win_key_desc(key: &str, mods: &str) => "{key} 发送 {mods}，在快捷键中显示为 ✦。它不再打开开始菜单，Win 组合键（如 Win+E）也用不了，除非键盘上有右 Win 键。", "{key} sends {mods}, shown as ✦ in shortcuts. It no longer opens the Start menu, and Win shortcuts such as Win+E stop working unless your keyboard has a right Win key.";
    hyper_left_alt_desc(key: &str, mods: &str) => "{key} 发送 {mods}，在快捷键中显示为 ✦。它不再当普通修饰键用，Alt 组合键（如 Alt+Tab）请改按右 Alt；右 Alt 是 AltGr 的键盘布局里没有可替代的键。", "{key} sends {mods}, shown as ✦ in shortcuts. It no longer works as a regular modifier; use Right Alt for Alt shortcuts such as Alt+Tab. On layouts where Right Alt is AltGr, there is no replacement.";
    hyper_off_desc(mods: &str) => "选一个不常用的键当 Hyper Key，按住它等于按住 {mods}。", "Pick a key you rarely use. Holding it acts as {mods}.";
    hyper_convert_prompt(n: usize) => "把 {n} 个布局快捷键换成 ✦+原来的主键？", "Change {n} layout shortcuts to ✦ + their current key?";
    hyper_convert_kept(m: usize, kept: &str) => "有 {m} 个会和别的快捷键撞上，保留原样：{kept}", "{m} would clash with other shortcuts and stay as they are: {kept}";
    hyper_kept_item(name: &str, key: &str) => "{name}（{key}）", "{name} ({key})";
    hyper_kept_notice(list: &str) => "以下快捷键和别的快捷键撞上，保留原样，可自行重录：{list}", "These shortcuts clash with others and were left as they are. You can re-record them: {list}";
}

impl Lang {
    /// 返回从零计数的切换器套在菜单和冲突说明中的名称。
    pub fn switcher_set_name(self, set: usize) -> String {
        if self == Lang::En {
            return format!("Switcher Set {}", set + 1);
        }
        const ORDINALS: [&str; 10] = ["一", "二", "三", "四", "五", "六", "七", "八", "九", "十"];
        let n = ORDINALS
            .get(set)
            .map_or_else(|| (set + 1).to_string(), |s| (*s).to_owned());
        format!("切换器第{n}套")
    }
}

#[cfg(test)]
mod tests {
    use super::{Lang, resolve};
    use crate::config::Language;

    /// 每个格式模板和静态条目都含中英文，英文模板不会意外退回中文。
    #[test]
    fn text_table_complete() {
        for &(zh, en) in super::LABELS.iter().chain(super::MESSAGES) {
            assert!(
                !zh.trim().is_empty() && !en.trim().is_empty(),
                "{zh:?}: {en:?}"
            );
            assert!(
                !en.chars().any(|c| ('\u{3000}'..='\u{9fff}').contains(&c)
                    || ('\u{ff00}'..='\u{ffef}').contains(&c)),
                "{en}"
            );
        }
    }

    /// 新版本提示的菜单项、通知正文与相对时间文字逐字固定，中英文都核对。
    #[test]
    fn update_texts_in_both_languages() {
        assert_eq!(Lang::Zh.update_menu("1.1.0"), "发现新版本 1.1.0，前往下载…");
        assert_eq!(
            Lang::En.update_notice("1.1.0"),
            "TabTile 1.1.0 is available. Click to download."
        );
        assert_eq!(Lang::Zh.ago_hours(3), "3 小时前");
        assert_eq!(Lang::En.ago_days(2), "2d ago");
    }

    /// 显式选择优先；跟随系统只按第一项判定，未匹配时使用英文。
    #[test]
    fn resolve_follows_first_preferred() {
        let cases: &[(Language, &[&str], Lang)] = &[
            (Language::System, &["zh-Hans-CN"], Lang::Zh),
            (Language::System, &["zh-Hant-TW"], Lang::Zh),
            (Language::System, &["zh-CN"], Lang::Zh),
            (Language::System, &["ZH"], Lang::Zh),
            (Language::System, &["en-US", "zh-Hans"], Lang::En),
            (Language::System, &["fr-FR"], Lang::En),
            (Language::System, &[], Lang::En),
            (Language::ZhHans, &["en-US"], Lang::Zh),
            (Language::En, &["zh-Hans"], Lang::En),
        ];
        for &(pref, tags, expected) in cases {
            let preferred: Vec<String> = tags.iter().map(|&tag| tag.to_owned()).collect();
            assert_eq!(resolve(pref, &preferred), expected, "{pref:?} {tags:?}");
        }
    }

    /// 界面语言的消息值可往返，旧消息缺少语言字段时沿用中文。
    #[test]
    fn lang_serde() {
        #[derive(serde::Deserialize)]
        struct Message {
            #[serde(default)]
            lang: Lang,
        }

        for (lang, name) in [(Lang::Zh, "zh"), (Lang::En, "en")] {
            assert_eq!(serde_json::to_value(lang).unwrap(), name);
            let msg: Message = serde_json::from_value(serde_json::json!({"lang": name})).unwrap();
            assert_eq!(msg.lang, lang);
        }
        assert_eq!(
            serde_json::from_str::<Message>("{}").unwrap().lang,
            Lang::Zh
        );
    }
}
