//! Windows 应用内更新：从常驻程序目录加载 WinSparkle，窗口事件经主线程派发。

use std::ffi::{CStr, CString, c_char};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock};

use tabtile_core::i18n::Lang;
use tabtile_core::update::{CheckGate, appcast_url, public_key};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueA};
use windows::core::{HSTRING, Owned, PCSTR, s, w};

use super::event_loop;
use crate::Event;

/// 仅安装版在主程序旁分发更新库。
const DLL: &str = "WinSparkle.dll";
/// WinSparkle 设置和跳过回调共用的当前用户注册表子键。
const REGISTRY_PATH: &CStr = c"Software\\TabTile\\WinSparkle";

/// 只认给定目录中的库文件，不尝试加载。
fn installed(dir: &Path) -> bool {
    dir.join(DLL).is_file()
}

/// 根据常驻程序所在目录判断能否提供应用内更新入口。
pub fn updater_installed() -> bool {
    std::env::current_exe().is_ok_and(|exe| exe.parent().is_some_and(installed))
}

/// WinSparkle 的通知回调不带参数，可能在库线程上执行。
type Callback = extern "C" fn();

/// 同一份声明决定字段类型和导出符号，所有函数解析成功后才能初始化。
macro_rules! winsparkle_api {
    ($($(#[$doc:meta])* $name:ident: $signature:ty,)+) => {
        /// WinSparkle 的 C 接口，指针在库驻留期间有效。
        struct Api {
            $($(#[$doc])* $name: $signature,)+
        }

        impl Api {
            /// 解析所需的全部导出；缺少任一项时报告原始符号名。
            ///
            /// # 安全性
            /// 调用方必须保证模块来自匹配的 WinSparkle 发布包，且在最后一次调用前不卸载。
            unsafe fn resolve(module: HMODULE) -> Result<Self, String> {
                Ok(Self {
                    $($name: {
                        let name = concat!("win_sparkle_", stringify!($name));
                        let symbol = PCSTR(concat!("win_sparkle_", stringify!($name), "\0").as_ptr());
                        // SAFETY: 模块已加载，符号为以 NUL 结尾的静态字符串。
                        let address = unsafe { GetProcAddress(module, symbol) }
                            .ok_or_else(|| format!("WinSparkle 缺少导出函数 {name}"))?;
                        // SAFETY: 以下各签名与头文件的 __cdecl 声明一致。
                        unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, $signature>(address) }
                    },)+
                })
            }
        }
    };
}

winsparkle_api! {
    /// 在读写任何配置前指定注册表路径。
    set_registry_path: unsafe extern "C" fn(*const c_char),
    /// 只有返回 1 才表示公钥被接受。
    set_eddsa_public_key: unsafe extern "C" fn(*const c_char) -> i32,
    /// 指定 Windows 更新清单。
    set_appcast_url: unsafe extern "C" fn(*const c_char),
    /// 公司、产品和当前版本均为 UTF-16 字符串。
    set_app_details: unsafe extern "C" fn(*const u16, *const u16, *const u16),
    /// 初始化前指定窗口语言。
    set_lang: unsafe extern "C" fn(*const c_char),
    /// 传 0 禁止库自行发起检查。
    set_automatic_check_for_updates: unsafe extern "C" fn(i32),
    /// 发现可用版本，库会显示更新窗口。
    set_did_find_update_callback: unsafe extern "C" fn(Callback),
    /// 未发现可用版本。
    set_did_not_find_update_callback: unsafe extern "C" fn(Callback),
    /// 检查或更新出错。
    set_error_callback: unsafe extern "C" fn(Callback),
    /// 用户关闭窗口，包括无更新和出错时的窗口。
    set_update_dismissed_callback: unsafe extern "C" fn(Callback),
    /// 用户跳过窗口所示版本。
    set_update_skipped_callback: unsafe extern "C" fn(Callback),
    /// 安装程序已启动，请求宿主退出。
    set_shutdown_request_callback: unsafe extern "C" fn(Callback),
    /// 启动更新库。
    init: unsafe extern "C" fn(),
    /// 发起一次带界面的检查，下载和安装都在更新窗口里确认。
    check_update_with_ui: unsafe extern "C" fn(),
    /// 宿主退出时结束更新界面。
    cleanup: unsafe extern "C" fn(),
}

/// 首次打开时才初始化，启动失败后本次运行沿用下载入口。
static API: OnceLock<Result<Api, String>> = OnceLock::new();
/// 清单与窗口的状态由主线程和库回调共同维护。
static GATE: Mutex<CheckGate> = Mutex::new(CheckGate::new());

/// 只在改变检查状态时持锁，库可能同步回调，调用库之前必须释放锁。
fn gate() -> MutexGuard<'static, CheckGate> {
    GATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// 发现更新时库会打开窗口，即使先前已关掉检查进度。
extern "C" fn did_find_update() {
    gate().found();
}

/// 无更新或出错时检查已结束，窗口仍可能等待用户关闭。
extern "C" fn finished() {
    gate().finished();
}

/// 关窗不会取消尚未返回的清单请求。
extern "C" fn update_dismissed() {
    gate().closed();
}

/// 跳过回调不带版本，库已将窗口中实际显示的版本写入当前用户的注册表。
extern "C" fn update_skipped() {
    // 三段十进制 u64、两个点和结尾 NUL 最多占 63 字节。
    let mut buf = [0u8; 64];
    let mut len = buf.len() as u32;
    // SAFETY: 路径和值名均为 NUL 结尾的窄字符串，缓冲区长度以字节计。
    let result = unsafe {
        RegGetValueA(
            HKEY_CURRENT_USER,
            PCSTR(REGISTRY_PATH.as_ptr().cast()),
            s!("SkipThisVersion"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    if result.is_err() {
        log::warn!("update: 无法读取跳过版本，错误码 {}", result.0);
        return;
    }
    if let Ok(value) = CStr::from_bytes_until_nul(&buf) {
        let version = value.to_string_lossy().into_owned();
        event_loop::post_job(move || event_loop::dispatch(Event::UpdateSkipped(version)));
    }
}

/// 安装器已启动，交给主线程按正常流程退出。
extern "C" fn shutdown_request() {
    event_loop::post_job(|| event_loop::dispatch(Event::QuitForUpdate));
}

/// 按当前界面语言配置并启动更新库。若公钥不被接受，立即中止，避免库接受未签名的更新。
fn init(api: &Api, lang: Lang) -> Result<(), String> {
    let key = CString::new(public_key()).map_err(|e| e.to_string())?;
    let url = CString::new(appcast_url("windows")).map_err(|e| e.to_string())?;
    let version = HSTRING::from(env!("CARGO_PKG_VERSION"));
    let language = match lang {
        // WinSparkle 0.9.4 的翻译目录名为小写，匹配时区分大小写，头文件示例中的大写地区码无法匹配中文。
        Lang::Zh => c"zh_cn",
        Lang::En => c"en",
    };
    // SAFETY: 各字符串均以 NUL 结尾，库在调用期间复制；回调为静态函数，初始化前注册。
    unsafe {
        (api.set_registry_path)(REGISTRY_PATH.as_ptr());
        if (api.set_eddsa_public_key)(key.as_ptr()) != 1 {
            return Err("WinSparkle 未接受更新公钥".into());
        }
        (api.set_appcast_url)(url.as_ptr());
        (api.set_app_details)(
            w!("Jason213").as_ptr(),
            w!("TabTile").as_ptr(),
            version.as_ptr(),
        );
        (api.set_lang)(language.as_ptr());
        (api.set_automatic_check_for_updates)(0);
        (api.set_did_find_update_callback)(did_find_update);
        (api.set_did_not_find_update_callback)(finished);
        (api.set_error_callback)(finished);
        (api.set_update_dismissed_callback)(update_dismissed);
        (api.set_update_skipped_callback)(update_skipped);
        (api.set_shutdown_request_callback)(shutdown_request);
        (api.init)();
    }
    Ok(())
}

/// 首次调用按主程序绝对路径加载更新库，失败返回原因。已有检查或窗口时不重复请求。
pub(super) fn show(lang: Lang) -> Result<(), String> {
    let api = API
        .get_or_init(|| {
            let path = std::env::current_exe()
                .map_err(|e| e.to_string())?
                .with_file_name(DLL);
            // SAFETY: 只加载主程序旁的指定库，依赖仅从系统目录搜索。初始化失败时释放本次加载的引用。
            let module = unsafe {
                Owned::new(
                    LoadLibraryExW(
                        &HSTRING::from(path.as_path()),
                        None,
                        LOAD_LIBRARY_SEARCH_SYSTEM32,
                    )
                    .map_err(|e| format!("加载 WinSparkle 失败：{e}"))?,
                )
            };
            // SAFETY: 安装包提供对应架构的 WinSparkle；成功后保留模块引用直到进程退出。
            let api = unsafe { Api::resolve(*module) }?;
            init(&api, lang)?;
            std::mem::forget(module);
            Ok(api)
        })
        .as_ref()
        .map_err(Clone::clone)?;
    let start = gate().try_start();
    if start {
        // SAFETY: 库已初始化并保持加载，检查期间不持有 GATE 锁。
        unsafe { (api.check_update_with_ui)() };
    }
    Ok(())
}

/// 主线程退出消息循环后只清理已启动的更新库，不卸载仍可能有工作线程的模块。
pub(super) fn cleanup() {
    if let Some(Ok(api)) = API.get() {
        // SAFETY: 仅在成功初始化后由主线程调用一次。
        unsafe { (api.cleanup)() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::ffi::CStr;
    use windows::core::PCWSTR;

    thread_local! {
        /// 各测试仅记录本线程初始化时实际传给库的参数，避免并行用例相互干扰。
        static CALLS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    /// 按调用顺序存下接口名或传入值，断言留在 Rust 测试函数中。
    fn record(value: impl Into<String>) {
        CALLS.with_borrow_mut(|calls| calls.push(value.into()));
    }

    /// 读取初始化时传入的窄字符串，指针仅在调用期间有效。
    unsafe extern "C" fn text(value: *const c_char) {
        // SAFETY: 初始化传入以 NUL 结尾的字符串。
        record(unsafe { CStr::from_ptr(value) }.to_string_lossy());
    }

    /// 记录实际公钥，返回指定的库校验结果。
    unsafe extern "C" fn key<const RESULT: i32>(value: *const c_char) -> i32 {
        // SAFETY: 公钥与其他窄字符串具有相同的调用契约。
        unsafe { text(value) };
        RESULT
    }

    /// 按头文件的宽字符串约定读回公司名、产品名和版本号。
    unsafe extern "C" fn details(company: *const u16, product: *const u16, version: *const u16) {
        for value in [company, product, version] {
            let value = PCWSTR(value);
            // SAFETY: 三个参数在本次调用期间均为以 NUL 结尾的 UTF-16 字符串。
            record(String::from_utf16_lossy(unsafe { value.as_wide() }));
        }
    }

    /// 记录自动检查开关的实际值。
    extern "C" fn automatic(enabled: i32) {
        record(format!("automatic={enabled}"));
    }

    /// 各注册接口记录自己的名称，便于检查注册是否遗漏或顺序改变。
    macro_rules! registration {
        ($name:ident) => {
            /// 仅记录注册动作，不调用系统或更新库。
            extern "C" fn $name(_: Callback) {
                record(stringify!($name));
            }
        };
    }
    registration!(found);
    registration!(not_found);
    registration!(error);
    registration!(dismissed);
    registration!(skipped);
    registration!(shutdown);

    /// 记录启动更新库的时点。
    extern "C" fn start() {
        record("init");
    }

    /// 初始化期间不应执行检查或退出清理。
    extern "C" fn unexpected() {
        record("unexpected");
    }

    /// 以本地函数替代库导出，RESULT 控制公钥是否被接受。
    fn stub<const RESULT: i32>() -> Api {
        Api {
            set_registry_path: text,
            set_eddsa_public_key: key::<RESULT>,
            set_appcast_url: text,
            set_app_details: details,
            set_lang: text,
            set_automatic_check_for_updates: automatic,
            set_did_find_update_callback: found,
            set_did_not_find_update_callback: not_found,
            set_error_callback: error,
            set_update_dismissed_callback: dismissed,
            set_update_skipped_callback: skipped,
            set_shutdown_request_callback: shutdown,
            init: start,
            check_update_with_ui: unexpected,
            cleanup: unexpected,
        }
    }

    /// 先确定存储位置与公钥，启动前设置手动检查和全部回调。
    #[test]
    fn init_calls_in_order() {
        for (lang, code) in [(Lang::Zh, "zh_cn"), (Lang::En, "en")] {
            init(&stub::<1>(), lang).unwrap();
            assert_eq!(
                CALLS.take(),
                [
                    r"Software\TabTile\WinSparkle",
                    public_key(),
                    "https://github.com/Jason213/TabTile/releases/latest/download/appcast-windows.xml",
                    "Jason213",
                    "TabTile",
                    env!("CARGO_PKG_VERSION"),
                    code,
                    "automatic=0",
                    "found",
                    "not_found",
                    "error",
                    "dismissed",
                    "skipped",
                    "shutdown",
                    "init",
                ]
            );
        }
    }

    /// 公钥设置只有返回 1 才算成功，其他结果之后不得再调用任何接口。
    #[test]
    fn init_stops_when_public_key_rejected() {
        for api in [stub::<0>(), stub::<-1>()] {
            assert!(init(&api, Lang::Zh).is_err());
            assert_eq!(CALLS.take(), [r"Software\TabTile\WinSparkle", public_key()]);
        }
    }

    /// 只认指定目录下的 DLL 文件，缺失或同名目录均不能启用。
    #[test]
    fn installed_requires_dll_beside_exe() {
        let dir = std::env::temp_dir().join(format!("tabtile-updater-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let dll = dir.join("WinSparkle.dll");
        assert!(!installed(&dir));
        std::fs::create_dir(&dll).unwrap();
        assert!(!installed(&dir));
        std::fs::remove_dir(&dll).unwrap();
        std::fs::write(dll, []).unwrap();
        assert!(installed(&dir));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
