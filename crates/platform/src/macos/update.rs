//! macOS 检查新版本：后台查询最新发布，用通知中心提示新版本，将点击交回主线程。

use std::cell::RefCell;

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{Bool, ProtocolObject};
use objc2::{AllocAnyThread, define_class, msg_send};
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{
    NSBundle, NSData, NSDictionary, NSError, NSHTTPURLResponse, NSMutableURLRequest, NSObject,
    NSObjectProtocol, NSString, NSURL, NSURLResponse, NSURLSession,
};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotificationRequest,
    UNNotificationResponse, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};

use super::{event_loop, mainq};
use crate::{Event, Notice};

/// 请求超时（秒）。
const TIMEOUT_SECS: f64 = 30.0;
/// 新版本通知的标识：同一标识的新通知替换旧的。
const NOTICE_ID: &str = "tabtile-update";
/// 通知 `userInfo` 里发布页网址的键。
const URL_KEY: &str = "url";

thread_local! {
    /// 通知中心只弱引用代理，这里保持强引用。
    static DELEGATE: RefCell<Option<Retained<NoticeDelegate>>> = const { RefCell::new(None) };
}

define_class!(
    // SAFETY: NSObject 没有子类化要求；本类不实现 Drop。代理方法可能在任意线程回调，本类不持有状态。
    #[unsafe(super = NSObject)]
    #[name = "TabTileUpdateNoticeDelegate"]
    struct NoticeDelegate;

    unsafe impl NSObjectProtocol for NoticeDelegate {}

    unsafe impl UNUserNotificationCenterDelegate for NoticeDelegate {
        /// 通知回调可能在后台线程执行，复制发布页后交给主线程判断点击动作。
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            completion: &DynBlock<dyn Fn()>,
        ) {
            let info = response.notification().request().content().userInfo();
            let url = info
                .objectForKey(&NSString::from_str(URL_KEY))
                .and_then(|o| o.downcast::<NSString>().ok());
            if let Some(url) = url {
                let url = url.to_string();
                mainq::run(move || event_loop::dispatch(Event::UpdateNoticeClicked(url)));
            }
            completion.call(());
        }
    }
);

/// 后台查询 `url`（GitHub 最新发布接口），带 `Accept: application/vnd.github+json` 与 `User-Agent: user_agent`，
/// 超时 30 秒。每次调用恰好回一次 `Event::ReleaseFetched`（在主线程派发）。
pub fn fetch_release(url: &str, user_agent: &str) {
    let Some(request) = release_request(url, user_agent) else {
        let reason = format!("网址无效：{url}");
        mainq::run(move || event_loop::dispatch(Event::ReleaseFetched(Err(reason))));
        return;
    };
    let handler = RcBlock::new(
        |data: *mut NSData, response: *mut NSURLResponse, error: *mut NSError| {
            // SAFETY: 三个指针由 NSURLSession 传入，在回调期间有效或为空。
            let result = unsafe { outcome(data.as_ref(), response.as_ref(), error.as_ref()) };
            mainq::run(move || event_loop::dispatch(Event::ReleaseFetched(result)));
        },
    );
    // SAFETY: 回调不捕获任何状态，可在 NSURLSession 的后台队列上调用。
    let task = unsafe {
        NSURLSession::sharedSession().dataTaskWithRequest_completionHandler(&request, &handler)
    };
    task.resume();
}

/// 构造查询请求：带 `Accept` 与 `User-Agent: user_agent`，超时 30 秒；网址无效时返回 `None`。
/// 不收发 Cookie，语言头固定为 `en`（否则系统会按本机语言自动填写），不带任何本机信息。
fn release_request(url: &str, user_agent: &str) -> Option<Retained<NSMutableURLRequest>> {
    let nsurl = NSURL::URLWithString(&NSString::from_str(url))?;
    let request = NSMutableURLRequest::requestWithURL(&nsurl);
    request.setTimeoutInterval(TIMEOUT_SECS);
    request.setHTTPShouldHandleCookies(false);
    request.setValue_forHTTPHeaderField(
        Some(&NSString::from_str("en")),
        &NSString::from_str("Accept-Language"),
    );
    request.setValue_forHTTPHeaderField(
        Some(&NSString::from_str("application/vnd.github+json")),
        &NSString::from_str("Accept"),
    );
    request.setValue_forHTTPHeaderField(
        Some(&NSString::from_str(user_agent)),
        &NSString::from_str("User-Agent"),
    );
    Some(request)
}

/// 把一次请求的完成参数变成结果：有错误、状态码不是 200、没有数据或不是 UTF-8 都算失败。
fn outcome(
    data: Option<&NSData>,
    response: Option<&NSURLResponse>,
    error: Option<&NSError>,
) -> Result<String, String> {
    if let Some(e) = error {
        return Err(e.localizedDescription().to_string());
    }
    let status = response
        .and_then(|r| r.downcast_ref::<NSHTTPURLResponse>())
        .map(|r| r.statusCode());
    if status != Some(200) {
        return Err(format!("HTTP 状态码 {status:?}"));
    }
    let bytes = data.map(NSData::to_vec).ok_or("响应没有内容")?;
    String::from_utf8(bytes).map_err(|_| "响应不是 UTF-8".to_owned())
}

/// 在应用包内运行时把通知代理交给通知中心（只装一次），返回是否在应用包内。启动完成前调用一次：
/// 用户点了上次运行留下的通知时，系统在启动期间把点击交给代理。不在应用包内时调用通知中心会抛异常，直接返回 false。
pub(crate) fn install_notice_delegate() -> bool {
    if NSBundle::mainBundle().bundleIdentifier().is_none() {
        return false;
    }
    DELEGATE.with_borrow_mut(|slot| {
        if slot.is_none() {
            // SAFETY: NoticeDelegate 没有实例变量，用 NSObject 的 init 初始化。
            let delegate: Retained<NoticeDelegate> =
                unsafe { msg_send![NoticeDelegate::alloc(), init] };
            UNUserNotificationCenter::currentNotificationCenter()
                .setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            *slot = Some(delegate);
        }
    });
    true
}

/// 发新版本通知（标题 TabTile，正文 `body`，备用发布页 `url`）。不在应用包内运行时直接返回 `Failed`：此时调用通知中心会抛异常。
/// 否则申请通知授权（首次会弹系统窗口），获准后提交通知，返回 `Pending`；结果以 `Event::UpdateNoticeDone` 送回主线程：
/// 系统接受通知或用户拒绝权限为 `true`，出错为 `false`。
pub(crate) fn post_update_notice(body: &str, url: &str) -> Notice {
    if !install_notice_delegate() {
        log::info!("update: 不在应用包内运行，跳过新版本通知");
        return Notice::Failed;
    }
    let center = UNUserNotificationCenter::currentNotificationCenter();
    let (body, url) = (body.to_owned(), url.to_owned());
    let handler = RcBlock::new(move |granted: Bool, error: *mut NSError| {
        if !granted.as_bool() {
            // SAFETY: error 由系统传入，回调期间有效或为空。
            let error = unsafe { error.as_ref() }.map(|e| e.localizedDescription().to_string());
            // 没有错误即用户拒绝（或此前已拒绝）：尊重选择，这一版不再申请；有错误时之后再试。
            log::info!("update: 未获得通知权限，不发新版本通知：{error:?}");
            done(error.is_none());
            return;
        }
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str("TabTile"));
        content.setBody(&NSString::from_str(&body));
        let info = NSDictionary::from_slices(
            &[&*NSString::from_str(URL_KEY)],
            &[&*NSString::from_str(&url)],
        );
        // SAFETY: 键和值都是 NSString，按任意对象字典传给 userInfo 只是放宽泛型，通知中心可序列化。
        let info: Retained<NSDictionary> = unsafe { Retained::cast_unchecked(info) };
        // SAFETY: 同上，userInfo 只含可序列化的字符串。
        unsafe { content.setUserInfo(&info) };
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(NOTICE_ID),
            &content,
            None,
        );
        let added = RcBlock::new(|error: *mut NSError| {
            // SAFETY: error 由系统传入，回调期间有效或为空。
            match unsafe { error.as_ref() } {
                None => log::info!("update: 已提交新版本通知"),
                Some(e) => log::warn!("update: 提交新版本通知失败 {}", e.localizedDescription()),
            }
            done(error.is_null());
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .addNotificationRequest_withCompletionHandler(&request, Some(&added));
    });
    center
        .requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert, &handler);
    Notice::Pending
}

/// 把异步通知的结果送回主线程（通知中心的回调在后台队列上）。
fn done(settled: bool) {
    mainq::run(move || event_loop::dispatch(Event::UpdateNoticeDone(settled)));
}

/// 用默认浏览器打开 `url`；网址无效时只记日志。
pub fn open_url(url: &str) {
    match NSURL::URLWithString(&NSString::from_str(url)) {
        Some(u) => {
            NSWorkspace::sharedWorkspace().openURL(&u);
        }
        None => log::warn!("update: 网址无效，无法打开：{url}"),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::Duration;

    use block2::RcBlock;
    use objc2_foundation::{NSData, NSError, NSURLResponse, NSURLSession};

    /// 向本机回环服务连发两次请求：服务器第一次就种下会话 Cookie，两次请求都不应带 Cookie；
    /// 语言头固定为 en，不透露本机的语言设置。服务线程收齐两份请求头（小写化）后经通道交回；
    /// 请求失败或服务端没收齐时按超时失败，不会一直等下去。
    #[test]
    fn release_request_sends_no_cookie_and_fixed_language() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/releases/latest", listener.local_addr().unwrap());
        let (heads_tx, heads_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let heads = (0..2)
                .map(|_| {
                    let (mut stream, _) = listener.accept().unwrap();
                    let (mut head, mut chunk) = (Vec::new(), [0u8; 1024]);
                    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = stream.read(&mut chunk).unwrap();
                        if n == 0 {
                            break;
                        }
                        head.extend_from_slice(&chunk[..n]);
                    }
                    stream
                        .write_all(b"HTTP/1.1 200 OK\r\nSet-Cookie: probe=1; Path=/\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                        .unwrap();
                    String::from_utf8_lossy(&head).to_ascii_lowercase()
                })
                .collect::<Vec<_>>();
            let _ = heads_tx.send(heads);
        });
        for _ in 0..2 {
            let (tx, rx) = std::sync::mpsc::channel();
            let handler = RcBlock::new(
                move |_: *mut NSData, _: *mut NSURLResponse, error: *mut NSError| {
                    let _ = tx.send(error.is_null());
                },
            );
            let request = super::release_request(&url, "TabTile/9.9.9").unwrap();
            // SAFETY: 回调只向通道发送请求是否成功，可在 NSURLSession 的后台队列上调用。
            unsafe {
                NSURLSession::sharedSession()
                    .dataTaskWithRequest_completionHandler(&request, &handler)
            }
            .resume();
            assert!(
                rx.recv_timeout(Duration::from_secs(10)).unwrap(),
                "请求失败"
            );
        }
        let heads = heads_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(
            heads.iter().all(|h| !h.contains("\r\ncookie:")),
            "{heads:?}"
        );
        assert!(
            heads
                .iter()
                .all(|h| h.contains("\r\naccept-language: en\r\n")),
            "{heads:?}"
        );
    }

    /// cargo test 的可执行文件没有应用包标识，此时调用通知中心会抛异常；必须直接返回 false。
    /// 同上：不在应用包内时不碰通知中心，返回 false。
    #[test]
    fn notice_delegate_skipped_outside_app_bundle() {
        assert!(!super::install_notice_delegate());
    }

    #[test]
    fn update_notice_skipped_outside_app_bundle() {
        assert_eq!(
            super::post_update_notice(
                "TabTile 9.9.9 is available. Click to download.",
                "https://example.com"
            ),
            crate::Notice::Failed
        );
    }
}
