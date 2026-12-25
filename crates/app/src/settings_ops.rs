//! 设置窗口请求的平台操作：登录项、应用识别、权限面板与启动设置进程。
//! 常驻进程用 `RealSettingsOps`；单元测试用 `fakes::FakeSettingsOps`，不碰真实的系统登记。

use std::path::Path;
use std::process::Child;
use std::sync::Mutex;

use tabtile_core::i18n::{Lang, Localized};
use tabtile_ipc::Permission;
use tabtile_platform::{AppEntry, LoginItem, PlatformError};

/// 设置窗口请求的平台操作。
pub trait SettingsOps {
    /// 查询辅助功能授权；只有启动时允许系统登记并提示用户。
    fn accessibility_trusted(&self, prompt: bool) -> bool;
    fn login_item(&self) -> Result<LoginItem, PlatformError>;
    fn set_login_item(&self, enabled: bool) -> Result<(), PlatformError>;
    fn running_apps(&self) -> Vec<AppEntry>;
    fn app_from_path(&self, path: &Path) -> Option<AppEntry>;
    fn app_name(&self, id: &str) -> Option<String>;
    /// 打开系统设置的对应授权面板（Windows 不需要授权，什么也不做）。
    fn open_permission(&self, which: Permission);
    /// 启动与本程序同目录的设置程序，返回进程号；失败时返回原因。
    fn spawn_settings(&self, endpoint: &str, lang: Lang) -> Result<u32, Localized<String>>;
    /// 先前启动的设置进程是否仍在运行。
    fn settings_running(&self, pid: u32) -> bool;
    /// 平台上报的 Hyper Key 拦截层状态。
    fn hyper_health(&self) -> tabtile_platform::HyperStatus;
    /// 仅在主线程查询。返回最近一次键盘映射的提示，不写入设备或修改配置。
    #[cfg(target_os = "macos")]
    fn function_key_notice(&self, lang: Lang) -> Option<String>;
}

/// 真实的平台操作。
pub struct RealSettingsOps;

/// 启动过的设置进程；查询是否在运行时顺带回收已退出的，避免留下僵尸进程。
static CHILDREN: Mutex<Vec<Child>> = Mutex::new(Vec::new());

/// 构造设置程序的完整启动参数；地址可包含空格。
fn launch_args(endpoint: &str, lang: Lang) -> [&str; 4] {
    [
        "--ipc",
        endpoint,
        "--lang",
        match lang {
            Lang::Zh => "zh",
            Lang::En => "en",
        },
    ]
}

impl SettingsOps for RealSettingsOps {
    fn accessibility_trusted(&self, prompt: bool) -> bool {
        tabtile_platform::accessibility_trusted(prompt)
    }

    fn hyper_health(&self) -> tabtile_platform::HyperStatus {
        tabtile_platform::hyper_health()
    }

    #[cfg(target_os = "macos")]
    fn function_key_notice(&self, lang: Lang) -> Option<String> {
        tabtile_platform::function_key_notice(lang)
    }

    fn login_item(&self) -> Result<LoginItem, PlatformError> {
        tabtile_platform::login_item()
    }

    fn set_login_item(&self, enabled: bool) -> Result<(), PlatformError> {
        tabtile_platform::set_login_item(enabled)
    }

    fn running_apps(&self) -> Vec<AppEntry> {
        tabtile_platform::running_apps()
    }

    fn app_from_path(&self, path: &Path) -> Option<AppEntry> {
        tabtile_platform::app_from_path(path)
    }

    fn app_name(&self, id: &str) -> Option<String> {
        tabtile_platform::app_name(id)
    }

    fn open_permission(&self, which: Permission) {
        #[cfg(target_os = "macos")]
        match which {
            Permission::Accessibility => tabtile_platform::open_accessibility_settings(),
            Permission::ScreenCapture => tabtile_platform::open_screen_capture_settings(),
        }
        #[cfg(windows)]
        let _ = which;
    }

    fn spawn_settings(&self, endpoint: &str, lang: Lang) -> Result<u32, Localized<String>> {
        let exe = std::env::current_exe()
            .map_err(|e| Localized::render(|_| e.to_string()))?
            .with_file_name(format!("tabtile-settings{}", std::env::consts::EXE_SUFFIX));
        let child = std::process::Command::new(&exe)
            .args(launch_args(endpoint, lang))
            .spawn()
            .map_err(|e| Localized::render(|lang| lang.path_error(exe.display(), &e)))?;
        let pid = child.id();
        CHILDREN
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(child);
        Ok(pid)
    }

    fn settings_running(&self, pid: u32) -> bool {
        let mut children = CHILDREN.lock().unwrap_or_else(|e| e.into_inner());
        children.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
        children.iter().any(|c| c.id() == pid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tabtile_core::i18n::Lang;

    /// 地址与语言作为独立参数传递，带空格的地址保持原样。
    #[test]
    fn launch_args_carry_lang() {
        for (lang, code) in [(Lang::Zh, "zh"), (Lang::En, "en")] {
            assert_eq!(
                launch_args("test endpoint", lang),
                ["--ipc", "test endpoint", "--lang", code]
            );
        }
    }
}
