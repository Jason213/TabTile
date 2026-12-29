//! 消息：JSON，一行一条。客户端连接后第一条必须是 `Hello`；版本不一致时服务端只回 `Hello` 并关闭连接。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
pub use tabtile_core::binding::BindingTarget;

/// 协议版本；设置程序与常驻程序来自同一安装包，正常一致。增减消息时加一。
pub const PROTOCOL: u32 = if cfg!(target_os = "macos") { 6 } else { 5 };

/// 连接方身份：设置窗口，或把“打开设置”转发给已运行实例的第二个实例。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Settings,
    Launcher,
}

/// 权限页要打开的系统设置面板（仅 macOS）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    Accessibility,
    ScreenCapture,
}

/// 客户端发给常驻进程的消息。`seq` 由设置窗口递增，常驻进程在最后一条 `State` 的 `ack` 里回带。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    Hello {
        protocol: u32,
        role: Role,
    },
    /// 仅 Launcher。
    OpenSettings,
    GetState,
    /// 整份配置（与 config.json 同格式）。
    Apply {
        seq: u64,
        config: serde_json::Value,
    },
    Import {
        seq: u64,
        config: serde_json::Value,
    },
    Record {
        seq: u64,
        target: BindingTarget,
    },
    /// 仅将组合回填给设置窗口，不注册、不保存。沿用 CancelRecord 和 State.ack。
    #[cfg(target_os = "macos")]
    RecordFunction {
        seq: u64,
    },
    /// 仅预设：跳过平台抓取，走与录制相同的判定。
    Bind {
        seq: u64,
        target: BindingTarget,
        shortcut: String,
    },
    CancelRecord,
    ListApps,
    AppFromPath {
        path: String,
    },
    SetLoginItem {
        seq: u64,
        enabled: bool,
    },
    OpenPermissionSettings {
        which: Permission,
    },
    /// 设置窗口进入（`on` 为真）或离开显示器页：常驻程序在各屏左上角显示或隐藏大号编号；设置程序断开时自动隐藏。
    ShowDisplayNumbers {
        on: bool,
    },
    /// 设置窗口请求安装更新，版本和打开方式由常驻程序决定。
    InstallUpdate,
    /// 退出常驻程序（设置窗口的“退出 TabTile”）；设置程序随连接断开退出。
    Quit,
}

/// 常驻进程发出的消息。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    Hello {
        protocol: u32,
    },
    State {
        ack: Option<u64>,
        /// 装箱：状态比其他消息大得多，不让每条消息都占它那么大；序列化格式与不装箱相同。
        state: Box<State>,
    },
    Error {
        message: String,
    },
    Recorded {
        outcome: RecordOutcome,
    },
    Apps {
        apps: Vec<AppInfo>,
    },
    AppFound {
        app: Option<AppInfo>,
    },
    /// 回 Launcher 的 `OpenSettings`：设置窗口已置前、正在启动或已启动。
    Opened,
    /// 让已连接的设置窗口到最前；`page` 不为空时同时切到该页（旧版本发来的消息没有该字段）。
    Raise {
        #[serde(default)]
        page: Option<SettingsPage>,
    },
}

/// 唤起设置窗口时可指定显示的页面。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingsPage {
    /// “关于”页（含版本、开发者、许可与 Slint 署名）。
    About,
    /// 首次使用或辅助功能未授权时显示的引导页。
    Welcome,
}

/// 一次录制（或预设绑定）的结果。未抓到键就被拒时 `shortcut` 为 `None`。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RecordOutcome {
    /// 录入应用功能键表单的草稿，仍需用户明确保存。
    #[cfg(target_os = "macos")]
    Captured {
        shortcut: String,
    },
    Saved {
        shortcut: String,
    },
    Conflict {
        shortcut: String,
        reason: String,
    },
    Rejected {
        shortcut: Option<String>,
        reason: String,
    },
    Cancelled,
}

/// 登录时启动的状态（以系统登记为准）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LoginState {
    Off,
    On,
    NeedsApproval,
    Error { message: String },
}

/// 一个应用：显示名与标识（macOS bundle id，Windows 小写 exe 文件名）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInfo {
    pub name: String,
    pub id: String,
}

/// 一个未生效的绑定及原因。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictInfo {
    pub target: BindingTarget,
    pub shortcut: String,
    pub reason: String,
}

/// 常驻进程检查新版本的结果，供设置窗口“关于”页显示。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UpdateStatus {
    /// 最近一次成功检查的时间（Unix 秒）；从未成功为 None。
    pub last_check: Option<u64>,
    /// 高于当前版本和跳过版本的最新正式发布，不看自动检查开关。
    pub available: Option<NewVersion>,
    /// 常驻程序可打开应用内更新窗口，缺省时只提供下载页。
    #[serde(default)]
    pub in_app: bool,
    /// 没有可提示的新版时，仍高于当前版本的已跳过版本号，不带 `v`。
    #[serde(default)]
    pub skipped: Option<String>,
}

/// 一个可下载的新版本。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewVersion {
    /// 版本号，不含 `v`，如 `1.1.0`。
    pub version: String,
    /// 该版本的发布页网址。
    pub page: String,
}

/// 常驻进程的当前状态，设置窗口据此显示。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// 常驻进程解析出的界面语言；旧消息缺字段时使用中文。
    #[serde(default)]
    pub lang: tabtile_core::i18n::Lang,
    /// 与 config.json 同格式的当前配置。
    pub config: serde_json::Value,
    pub conflicts: Vec<ConflictInfo>,
    pub paused: bool,
    /// 仅 macOS 为 `Some`。
    pub accessibility: Option<bool>,
    /// 仅 macOS 为 `Some`。
    pub screen_capture: Option<bool>,
    pub login_item: LoginState,
    pub version: String,
    pub config_path: String,
    /// 例外应用与布局忽略中各标识的显示名（取不到的不列）。
    pub app_names: BTreeMap<String, String>,
    /// 启动时配置文件无法读取的说明（原因与原文件的备份情况）；配置文件正常时为 `None`。
    /// 带默认值：旧版常驻进程不发这一项时按 `None` 处理。
    #[serde(default)]
    pub config_notice: Option<String>,
    /// 当前连接的显示器，顺序即“移到第 N 块显示器”的编号（与布局计算同一排序）。
    /// 带默认值：旧版常驻进程不发这一项时按空列表处理。
    #[serde(default)]
    pub displays: Vec<DisplayInfo>,
    /// 检查新版本的结果。带默认值：旧版常驻进程不发这一项时按从未检查处理。
    #[serde(default)]
    pub update: UpdateStatus,
    /// Hyper Key 的状态。带默认值：旧版常驻进程不发这一项时按关闭处理。
    #[serde(default)]
    pub hyper: tabtile_core::hyper::HyperStatus,
    /// macOS 最近一次应用功能键的提示，按 lang 本地化。缺省表示没有需要显示的提示。
    /// 仅描述运行时映射，不能据此判断配置是否保存成功。
    #[cfg(target_os = "macos")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function_key_notice: Option<String>,
}

/// 设置程序画显示器示意图所需的一块显示器：全局坐标中的外框，以及是否为主屏（外框左上角为原点的那块）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub frame: tabtile_core::geometry::Rect,
    pub primary: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use tabtile_core::action::Action;

    /// 引导页的 Raise 消息以 welcome 表示，往返保留页面。
    #[test]
    fn settings_page_welcome_round_trip() {
        let msg = ServerMsg::Raise {
            page: Some(SettingsPage::Welcome),
        };
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["page"], "welcome");
        assert_eq!(serde_json::from_value::<ServerMsg>(json).unwrap(), msg);
    }

    /// 旧状态缺少语言字段时仍可读取，连接版本使用新协议号。
    #[test]
    fn protocol_bumped() {
        assert_eq!(PROTOCOL, if cfg!(target_os = "macos") { 6 } else { 5 });
        let mut json = serde_json::to_value(state(LoginState::Off)).unwrap();
        json.as_object_mut().unwrap().remove("lang");
        assert_eq!(
            serde_json::from_value::<State>(json).unwrap().lang,
            tabtile_core::i18n::Lang::Zh
        );
    }

    /// 旧的更新状态保留发布页，默认使用下载动作且没有跳过记录。
    #[test]
    fn old_update_status_defaults_to_download() {
        let old = serde_json::json!({
            "last_check": 123,
            "available": { "version": "1.2.0", "page": "https://example.com/v1.2.0" }
        });
        let status: UpdateStatus = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(status).unwrap(),
            serde_json::json!({
                "last_check": 123, "available": old["available"],
                "in_app": false, "skipped": null
            })
        );
    }

    /// 设置程序只发送安装意图，不指定下载地址或版本。
    #[test]
    fn install_update_has_no_payload() {
        let json = serde_json::json!({"type": "install_update"});
        let msg: ClientMsg = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(msg).unwrap(), json);
    }

    /// 旧状态缺少显示器字段时仍可读取，结果为空列表。
    #[test]
    fn old_state_without_displays_parses() {
        let mut json = serde_json::to_value(state(LoginState::Off)).unwrap();
        json.as_object_mut().unwrap().remove("displays");
        assert!(
            serde_json::from_value::<State>(json)
                .unwrap()
                .displays
                .is_empty()
        );
    }

    /// 旧版常驻进程不发 hyper 时按关闭处理。
    #[test]
    fn old_state_without_hyper_parses() {
        let mut json = serde_json::to_value(state(LoginState::Off)).unwrap();
        json.as_object_mut().unwrap().remove("hyper");
        assert_eq!(
            serde_json::from_value::<State>(json).unwrap().hyper,
            tabtile_core::hyper::HyperStatus::Off
        );
    }

    /// 设置程序请常驻程序显示或隐藏各屏编号的消息格式（两端各自序列化，字段名与标签值即协议的一部分）。
    #[test]
    fn show_display_numbers_json_shape() {
        assert_eq!(
            serde_json::to_string(&ClientMsg::ShowDisplayNumbers { on: true }).unwrap(),
            r#"{"type":"show_display_numbers","on":true}"#
        );
    }

    #[test]
    fn record_outcome_json_shape() {
        let o = RecordOutcome::Conflict {
            shortcut: "ctrl+alt+k".into(),
            reason: "与「贴上」重复".into(),
        };
        assert_eq!(
            serde_json::to_string(&o).unwrap(),
            r#"{"type":"conflict","shortcut":"ctrl+alt+k","reason":"与「贴上」重复"}"#
        );
    }

    fn state(login: LoginState) -> State {
        State {
            lang: tabtile_core::i18n::Lang::Zh,
            config: serde_json::json!({"version": 1}),
            conflicts: vec![ConflictInfo {
                target: BindingTarget::Action(Action::MoveUp),
                shortcut: "ctrl+alt+up".into(),
                reason: "已被系统或其他程序占用".into(),
            }],
            paused: false,
            accessibility: Some(true),
            screen_capture: None,
            login_item: login,
            version: "0.1.0".into(),
            config_path: "/tmp/config.json".into(),
            app_names: [("com.example.a".to_owned(), "A".to_owned())].into(),
            config_notice: None,
            update: Default::default(),
            displays: Vec::new(),
            hyper: Default::default(),
            #[cfg(target_os = "macos")]
            function_key_notice: None,
        }
    }

    #[test]
    fn function_key_notice_is_optional() {
        let original = state(LoginState::Off);
        let mut json = serde_json::to_value(&original).unwrap();
        assert!(json.get("function_key_notice").is_none());
        assert_eq!(
            serde_json::from_value::<State>(json.clone()).unwrap(),
            original
        );
        json["function_key_notice"] = "F4".into();
        let parsed = serde_json::from_value::<State>(json.clone()).unwrap();
        #[cfg(target_os = "macos")]
        assert_eq!(serde_json::to_value(parsed).unwrap(), json);
        #[cfg(windows)]
        assert_eq!(parsed, original);
    }

    #[test]
    fn state_round_trip_with_login_error() {
        let m = ServerMsg::State {
            ack: Some(3),
            state: Box::new(state(LoginState::Error {
                message: "系统错误".into(),
            })),
        };
        let text = serde_json::to_string(&m).unwrap();
        assert_eq!(serde_json::from_str::<ServerMsg>(&text).unwrap(), m);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn function_capture_round_trip() {
        let msg = ClientMsg::RecordFunction { seq: 7 };
        assert_eq!(
            serde_json::from_value::<ClientMsg>(serde_json::to_value(&msg).unwrap()).unwrap(),
            msg
        );
        let reply = ServerMsg::Recorded {
            outcome: RecordOutcome::Captured {
                shortcut: "shift+f4".into(),
            },
        };
        assert_eq!(
            serde_json::from_value::<ServerMsg>(serde_json::to_value(&reply).unwrap()).unwrap(),
            reply
        );
    }

    #[test]
    fn rejected_without_shortcut_round_trip() {
        for o in [
            RecordOutcome::Rejected {
                shortcut: None,
                reason: "请先恢复全部快捷键再录制。".into(),
            },
            RecordOutcome::Rejected {
                shortcut: Some("shift+a".into()),
                reason: "至少要包含 ⌃、⌥ 或 ⌘".into(),
            },
        ] {
            let m = ServerMsg::Recorded { outcome: o };
            let text = serde_json::to_string(&m).unwrap();
            assert_eq!(serde_json::from_str::<ServerMsg>(&text).unwrap(), m);
        }
    }

    #[test]
    fn client_msgs_round_trip() {
        let msgs = [
            ClientMsg::Hello {
                protocol: PROTOCOL,
                role: Role::Settings,
            },
            ClientMsg::Record {
                seq: 1,
                target: BindingTarget::NewSwitcherSet,
            },
            ClientMsg::Bind {
                seq: 2,
                target: BindingTarget::SwitcherSet(1),
                shortcut: "alt+grave".into(),
            },
            ClientMsg::OpenPermissionSettings {
                which: Permission::ScreenCapture,
            },
            ClientMsg::Quit,
        ];
        for m in msgs {
            let text = serde_json::to_string(&m).unwrap();
            assert_eq!(serde_json::from_str::<ClientMsg>(&text).unwrap(), m);
        }
    }
}
