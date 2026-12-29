//! macOS 应用内更新：首次手动检查时加载应用包中的 Sparkle。

use std::cell::RefCell;
use std::path::Path;

use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_foundation::{NSBundle, NSError, NSObject, NSObjectProtocol, NSString};
use tabtile_core::update::appcast_url;

use super::{event_loop, mainq};
use crate::Event;

/// 检测与运行时加载使用同一个应用包相对路径。
const FRAMEWORK: &str = "Contents/Frameworks/Sparkle.framework";

/// 应用包 `bundle` 同时含框架目录和非空公钥 `key` 才提供安装入口。
fn installed(bundle: &Path, key: Option<&str>) -> bool {
    key.is_some_and(|key| !key.trim().is_empty()) && bundle.join(FRAMEWORK).is_dir()
}

/// 启动时只检查主应用包与公钥，不加载框架或发起网络请求。
pub fn updater_installed() -> bool {
    let bundle = NSBundle::mainBundle();
    let key = bundle
        .objectForInfoDictionaryKey(&NSString::from_str("SUPublicEDKey"))
        .and_then(|value| value.downcast::<NSString>().ok())
        .map(|key| key.to_string());
    installed(Path::new(&bundle.bundlePath().to_string()), key.as_deref())
}

/// 仅 Sparkle 的跳过选择（0）返回窗口中的版本号，安装和关闭不改变提醒状态。
fn skipped_version(choice: isize, version: &str) -> Option<String> {
    (choice == 0).then(|| version.to_owned())
}

define_class!(
    // SAFETY: NSObject 无额外子类化要求，代理与更新控制器只在主线程使用。
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "TabTileUpdaterDelegate"]
    struct UpdaterDelegate;

    unsafe impl NSObjectProtocol for UpdaterDelegate {}

    impl UpdaterDelegate {
        /// 向更新器提供本平台的正式版清单地址。
        #[unsafe(method_id(feedURLStringForUpdater:))]
        fn feed_url(&self, _updater: &AnyObject) -> Retained<NSString> {
            NSString::from_str(&appcast_url("macos"))
        }

        /// 按用户选择的更新项记录版本，不使用每日检查缓存的标签。
        #[unsafe(method(updater:userDidMakeChoice:forUpdate:state:))]
        fn user_choice(&self, _updater: &AnyObject, choice: isize, item: &AnyObject, _state: &AnyObject) {
            // SAFETY: 此回调的更新项为 SUAppcastItem，versionString 返回非空 NSString。
            let version: Retained<NSString> = unsafe { msg_send![item, versionString] };
            if let Some(version) = skipped_version(choice, &version.to_string()) {
                mainq::run(move || event_loop::dispatch(Event::UpdateSkipped(version)));
            }
        }
    }
);

/// 主线程持有的更新会话，控制器与代理共用进程生命周期。
struct Updater {
    /// 重复检查交给同一控制器，避免打断已打开的更新窗口。
    controller: Retained<AnyObject>,
    /// Sparkle 对代理只有弱引用，必须由应用保持其存活。
    _delegate: Retained<UpdaterDelegate>,
}

thread_local! {
    /// 首次成功启动后复用，常驻程序退出时释放。
    static UPDATER: RefCell<Option<Updater>> = const { RefCell::new(None) };
}

impl Updater {
    /// 在主线程加载随包框架并启动更新器，失败时返回可供日志记录的原因。
    fn start(mtm: MainThreadMarker) -> Result<Self, String> {
        let path = NSBundle::mainBundle()
            .bundlePath()
            .stringByAppendingPathComponent(&NSString::from_str(FRAMEWORK));
        let framework = NSBundle::bundleWithPath(&path).ok_or("找不到 Sparkle 框架")?;
        // SAFETY: 只加载主应用包内固定位置、随应用一起签名的框架。
        unsafe { framework.loadAndReturnError() }
            .map_err(|e| e.localizedDescription().to_string())?;
        let class =
            AnyClass::get(c"SPUStandardUpdaterController").ok_or("找不到 Sparkle 更新控制器")?;
        // SAFETY: 代理无实例变量，使用 NSObject 的 init 初始化。
        let delegate: Retained<UpdaterDelegate> =
            unsafe { msg_send![UpdaterDelegate::alloc(mtm), init] };
        // SAFETY: 按 SPUStandardUpdaterController 的指定初始化方法传入代理和空的界面代理。
        // 先不自动启动，以便从 startUpdater: 取得配置错误。
        let controller: Option<Retained<AnyObject>> = unsafe {
            let allocated: Allocated<AnyObject> = msg_send![class, alloc];
            msg_send![
                allocated,
                initWithStartingUpdater: false,
                updaterDelegate: &*delegate,
                userDriverDelegate: std::ptr::null::<AnyObject>()
            ]
        };
        let controller = controller.ok_or("无法创建 Sparkle 更新控制器")?;
        // SAFETY: 控制器的 updater 属性为 SPUUpdater，startUpdater: 返回 BOOL 并通过 NSError 说明失败原因。
        let started: Result<(), Retained<NSError>> = unsafe {
            let updater: Retained<AnyObject> = msg_send![&*controller, updater];
            msg_send![&*updater, startUpdater: _]
        };
        started.map_err(|e| e.localizedDescription().to_string())?;
        Ok(Self {
            controller,
            _delegate: delegate,
        })
    }
}

/// 在主线程请求手动检查，首次启动失败时返回原因，让常驻程序切换到下载入口。
pub(super) fn show(mtm: MainThreadMarker) -> Result<(), String> {
    UPDATER.with_borrow_mut(|slot| {
        let updater = match slot {
            Some(updater) => updater,
            None => slot.insert(Updater::start(mtm)?),
        };
        // SAFETY: 控制器已在主线程启动，checkForUpdates: 允许发送者为空。
        let _: () = unsafe {
            msg_send![&*updater.controller, checkForUpdates: std::ptr::null::<AnyObject>()]
        };
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 应用包须同时包含框架与非空公钥才可提供安装入口。
    #[test]
    fn installed_requires_framework_and_key() {
        let bundle =
            std::env::temp_dir().join(format!("tabtile-sparkle-{}.app", std::process::id()));
        std::fs::create_dir(&bundle).unwrap();
        assert!(!installed(&bundle, None));
        assert!(!installed(&bundle, Some("key")));
        std::fs::create_dir_all(bundle.join("Contents/Frameworks/Sparkle.framework")).unwrap();
        assert!(!installed(&bundle, None));
        assert!(!installed(&bundle, Some(" \t\n")));
        assert!(installed(&bundle, Some(" key\n")));
        std::fs::remove_dir_all(bundle).unwrap();
    }

    /// 跳过时使用窗口所示版本，安装和关窗都不改变跳过记录。
    #[test]
    fn only_skip_choice_reports_version() {
        assert_eq!(skipped_version(0, "1.2.3").as_deref(), Some("1.2.3"));
        assert_eq!(skipped_version(1, "1.2.3"), None);
        assert_eq!(skipped_version(2, "1.2.3"), None);
    }
}
