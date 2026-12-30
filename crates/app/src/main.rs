//! TabTile 常驻程序入口。
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::PathBuf;
use std::time::Duration;

use tabtile::bridge::Bridge;
use tabtile::handler::AppHandler;
use tabtile_core::config::{LoadSource, load, save_atomic};
use tabtile_ipc::{ListenError, forward_open_settings};

/// 入口：解析 `--config <path>`；macOS 另有 `--cmdtab-record-dir <dir>`，供集成测试启动的实例把 ⌘Tab 恢复记录放到隔离目录
/// （不指定时在配置目录，与 `--config` 无关，换配置启动也能恢复上次异常退出留下的系统位）；debug 构建的 Windows 另有
/// `--test-drop-hook-after <vk>:<down|up>:<n>`，让键盘钩子处理完第 n 个该键事件后自行卸载，用于测试失效恢复。
/// 初始化日志；同一配置文件已有常驻实例时把“打开设置”转发给它后退出，否则载入配置并进入事件循环。
fn main() {
    let mut args = std::env::args().skip(1);
    let mut config = None;
    while let Some(a) = args.next() {
        if a == "--config" {
            config = args.next().map(PathBuf::from);
        }
        #[cfg(target_os = "macos")]
        if a == "--cmdtab-record-dir"
            && let Some(dir) = args.next()
        {
            tabtile_platform::set_cmdtab_record_dir(PathBuf::from(dir));
        }
        #[cfg(all(windows, debug_assertions))]
        if a == "--test-drop-hook-after"
            && let Some(spec) = args.next()
            && let [vk, dir, n] = spec.split(':').collect::<Vec<_>>()[..]
            && let (Ok(vk), Ok(n)) = (
                vk.strip_prefix("0x")
                    .map_or_else(|| vk.parse(), |h| u16::from_str_radix(h, 16)),
                n.parse(),
            )
        {
            tabtile_platform::debug_drop_hook_after(vk, dir == "down", n);
        }
    }
    // 安装后重新启动不携带命令行参数，显式指定配置路径的实例只打开下载页。
    let default_config = config.is_none();
    let config = config.unwrap_or_else(|| tabtile_platform::config_dir().join("config.json"));
    tabtile_platform::init_process();
    let log_dir = config
        .parent()
        .unwrap_or(std::path::Path::new("."))
        .join("logs");
    if let Err(e) = tabtile::logging::init(&log_dir) {
        eprintln!("无法初始化日志 {}：{e}", log_dir.display());
    }
    // 先确定由谁常驻：同一配置文件已有实例时，把“打开设置”转发给它后退出，不读写配置、不写 app: start。
    let ipc = tabtile_ipc::config_identity(&config).map(|id| {
        let ep = tabtile_ipc::endpoint_for(&id);
        let listened = tabtile_ipc::listen(&ep);
        (ep, listened)
    });
    if let Ok((ep, Err(ListenError::AlreadyRunning))) = &ipc {
        match forward_open_settings(ep, Duration::from_secs(3)) {
            Ok(()) => {
                log::info!("app: forwarded to running instance");
                std::process::exit(0);
            }
            Err(e) => {
                log::warn!("app: forward failed {e}");
                std::process::exit(1);
            }
        }
    }
    // 资源测试据此确认被测进程与本次构建一致。
    log::info!(
        "app: start pid={} exe={} version={}",
        std::process::id(),
        std::env::current_exe().map_or_else(|_| String::new(), |p| p.display().to_string()),
        env!("CARGO_PKG_VERSION")
    );
    let report = load(&config);
    log::info!("config: {} source={:?}", config.display(), report.source);
    for w in &report.warnings {
        log::warn!("config: {w}");
    }
    let first_run = report.source == LoadSource::Missing;
    if first_run && let Err(e) = save_atomic(&config, &report.config) {
        log::warn!("config: 写出默认配置失败：{e}");
    }
    let (bridge, available) = match ipc {
        Ok((ep, Ok(listener))) => {
            log::info!("ipc: listen endpoint={ep}");
            (Bridge::start(listener, ep), true)
        }
        Ok((_, Err(e))) => {
            log::warn!("ipc: unavailable {e:?}");
            (Bridge::detached(None), false)
        }
        Err(e) => {
            log::warn!("ipc: unavailable {e}");
            (Bridge::detached(None), false)
        }
    };
    let unreadable = (report.source == LoadSource::Unreadable).then(|| {
        tabtile_core::i18n::Localized::render(|lang| {
            report
                .warnings_in(lang)
                .join(tabtile_core::i18n::SEPARATOR.text(lang))
        })
    });
    let mut handler = AppHandler::new(report.config, config, log_dir, bridge, first_run);
    if default_config && tabtile_platform::updater_installed() {
        handler.enable_in_app_update();
    }
    if let Some(reason) = unreadable {
        handler.config_unreadable(reason);
    }
    if !available {
        handler.ipc_unavailable();
    }
    tabtile_platform::run(Box::new(handler));
}
