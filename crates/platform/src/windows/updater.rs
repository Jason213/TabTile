//! Windows 应用内更新入口。

use super::Control;
use tabtile_core::i18n::Lang;

/// 当前不提供应用内更新，入口使用发布页。
pub fn updater_installed() -> bool {
    false
}

impl Control {
    /// 无法展示指定语言的更新窗口时返回原因，交由常驻程序打开发布页。
    pub fn show_updater(&mut self, _lang: Lang) -> Result<(), String> {
        Err("应用内更新不可用".into())
    }
}
