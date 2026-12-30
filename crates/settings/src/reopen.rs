//! 版本不一致时，请旧常驻程序退出，再由新常驻程序打开设置。

use std::path::Path;
use std::time::{Duration, Instant};

use tabtile_ipc::{ClientMsg, Role, connect_timeout, forward_open_settings};

/// 设置程序须位于应用包的 Contents/MacOS 目录，包外运行时不提供重开。
pub fn app_bundle(exe: &Path) -> Option<&Path> {
    let dir = exe.parent()?;
    let bundle = dir.parent()?.parent()?;
    (dir.ends_with("Contents/MacOS") && bundle.extension()? == "app").then_some(bundle)
}

/// 旧端退出与新端确认打开设置分别计时。
pub struct Timing {
    pub quit: Duration,
    pub launch: Duration,
}

/// 是否已确认旧端退出决定了失败时应提示的手动恢复步骤。
#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    DidNotQuit,
    DidNotOpen,
}

/// 在独立连接上用对端的 `protocol` 请求退出，确认断开后只调用一次 `open`。
/// 新端须在 `timing` 限定的时间内通过原地址确认已打开设置，否则返回失败的阶段。
pub fn run(
    endpoint: &str,
    protocol: u32,
    timing: Timing,
    open: impl FnOnce(),
) -> Result<(), Failure> {
    let deadline = Instant::now() + timing.quit;
    let (mut tx, rx) = connect_timeout(endpoint, timing.quit).map_err(|_| Failure::DidNotQuit)?;
    tx.send(&ClientMsg::Hello {
        protocol,
        role: Role::Settings,
    })
    .and_then(|()| tx.send(&ClientMsg::Quit))
    .and_then(|()| rx.wait_for_close(deadline))
    .map_err(|_| Failure::DidNotQuit)?;

    let deadline = Instant::now() + timing.launch;
    open();
    while Instant::now() < deadline {
        if forward_open_settings(endpoint, deadline.saturating_duration_since(Instant::now()))
            .is_ok()
        {
            return Ok(());
        }
        std::thread::sleep(
            Duration::from_millis(100).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
    Err(Failure::DidNotOpen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread::{self, JoinHandle};
    use tabtile_ipc::{ClientMsg, PROTOCOL, Role, ServerMsg, endpoint_for, listen};

    const TIMING: Timing = Timing {
        quit: Duration::from_secs(1),
        launch: Duration::from_secs(1),
    };

    /// 旧端只接受自己的协议和设置身份；释放监听后由测试决定何时断开已接入的连接。
    fn old_server(
        name: &str,
        before_close: impl FnOnce(&mut tabtile_ipc::Sender) + Send + 'static,
    ) -> (String, JoinHandle<()>) {
        let ep = endpoint_for(Path::new(&format!(
            "settings-reopen-{}-{name}",
            std::process::id()
        )));
        let listener = listen(&ep).unwrap();
        let server = thread::spawn(move || {
            let (mut tx, mut rx) = listener.accept().unwrap();
            drop(listener);
            assert_eq!(
                rx.recv().unwrap(),
                Some(ClientMsg::Hello {
                    protocol: 5,
                    role: Role::Settings
                })
            );
            tx.send(&ServerMsg::Hello { protocol: 5 }).unwrap();
            assert_eq!(rx.recv().unwrap(), Some(ClientMsg::Quit));
            before_close(&mut tx);
        });
        (ep, server)
    }

    /// 模拟新端在启动后才开始监听，只有收到当前协议的启动器请求才确认。
    fn new_server(ep: &str) -> JoinHandle<()> {
        let ep = ep.to_owned();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(120));
            let listener = listen(&ep).unwrap();
            let (mut tx, mut rx) = listener.accept().unwrap();
            assert_eq!(
                rx.recv().unwrap(),
                Some(ClientMsg::Hello {
                    protocol: PROTOCOL,
                    role: Role::Launcher
                })
            );
            tx.send(&ServerMsg::Hello { protocol: PROTOCOL }).unwrap();
            assert_eq!(rx.recv().unwrap(), Some(ClientMsg::OpenSettings));
            tx.send(&ServerMsg::Opened).unwrap();
        })
    }

    /// 旧端尚未断开时，即使已经收到回复也不能启动新程序。
    #[test]
    fn opens_only_after_quit_then_forwards_settings() {
        let (opened, check) = mpsc::channel();
        let (ep, old) = old_server("success", move |_| {
            assert_eq!(
                check.recv_timeout(Duration::from_millis(40)),
                Err(mpsc::RecvTimeoutError::Timeout)
            );
        });
        let mut new = None;
        let result = run(&ep, 5, TIMING, || {
            let _ = opened.send(());
            new = Some(new_server(&ep));
        });
        assert_eq!(result, Ok(()));
        old.join().unwrap();
        new.unwrap().join().unwrap();
    }

    /// 旧协议独有的推送不能代替连接结束，也不能使退出流程报错。
    #[test]
    fn unknown_message_before_eof_is_ignored() {
        let (ready, check) = mpsc::channel();
        let (ep, old) = old_server("unknown", move |tx| {
            tx.send(&serde_json::json!({"type": "legacy_notice"}))
                .unwrap();
            thread::sleep(Duration::from_millis(40));
            ready.send(()).unwrap();
        });
        let mut new = None;
        let result = run(&ep, 5, TIMING, || {
            check.try_recv().expect("提前打开了应用");
            new = Some(new_server(&ep));
        });
        assert_eq!(result, Ok(()));
        old.join().unwrap();
        new.unwrap().join().unwrap();
    }

    /// 即使旧端已经撤销监听，只要退出连接仍在就不能打开应用。
    #[test]
    fn quit_timeout_never_opens() {
        let (release, hold) = mpsc::channel::<()>();
        let (ep, old) = old_server("stuck", move |tx| {
            tx.send(&serde_json::json!({"type": "legacy_state"}))
                .unwrap();
            let _ = hold.recv_timeout(Duration::from_secs(2));
        });
        let timing = Timing {
            quit: Duration::from_millis(150),
            ..TIMING
        };
        let mut opens = 0;
        let result = run(&ep, 5, timing, || opens += 1);
        drop(release);
        assert_eq!(result, Err(Failure::DidNotQuit));
        assert_eq!(opens, 0);
        old.join().unwrap();
    }

    /// 新端一直没有监听时也只请求启动一次，避免创建多个进程。
    #[test]
    fn launch_timeout_when_no_listener() {
        let (ep, old) = old_server("missing", |_| {});
        let timing = Timing {
            launch: Duration::from_millis(150),
            ..TIMING
        };
        let mut opens = 0;
        let result = run(&ep, 5, timing, || opens += 1);
        assert_eq!(result, Err(Failure::DidNotOpen));
        assert_eq!(opens, 1);
        old.join().unwrap();
    }

    /// 新端只回复握手时仍要等确认，转发不能超出总时限或留下阻塞的读线程。
    #[test]
    fn launch_deadline_includes_wait_for_opened() {
        let (ep, old) = old_server("silent", |_| {});
        let timing = Timing {
            launch: Duration::from_millis(150),
            ..TIMING
        };
        let (closed, check) = mpsc::channel();
        let mut new = None;
        let start = Instant::now();
        let result = run(&ep, 5, timing, || {
            let listener = listen(&ep).unwrap();
            new = Some(thread::spawn(move || {
                let (mut tx, mut rx) = listener.accept().unwrap();
                rx.recv::<ClientMsg>().unwrap();
                tx.send(&ServerMsg::Hello { protocol: PROTOCOL }).unwrap();
                assert_eq!(rx.recv().unwrap(), Some(ClientMsg::OpenSettings));
                assert_eq!(rx.recv::<ClientMsg>().unwrap(), None);
                closed.send(()).unwrap();
            }));
        });
        assert_eq!(result, Err(Failure::DidNotOpen));
        assert!(start.elapsed() < Duration::from_secs(1));
        check
            .recv_timeout(Duration::from_secs(1))
            .expect("超时后连接仍未释放");
        old.join().unwrap();
        new.unwrap().join().unwrap();
    }

    /// 只接受应用包里实际放置设置程序的目录，开发目录不能作为应用打开。
    #[test]
    fn settings_bundle_path() {
        assert_eq!(
            app_bundle(Path::new(
                "/tmp/Tab Tile.app/Contents/MacOS/tabtile-settings"
            )),
            Some(Path::new("/tmp/Tab Tile.app"))
        );
        assert_eq!(
            app_bundle(Path::new("/tmp/target/debug/tabtile-settings")),
            None
        );
        assert_eq!(
            app_bundle(Path::new("/tmp/target/Contents/MacOS/tabtile-settings")),
            None
        );
    }
}
