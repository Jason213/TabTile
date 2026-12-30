//! 启动器与设置程序共用的打开设置请求。

use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::{ClientMsg, PROTOCOL, Role, ServerMsg};

/// 把“打开设置”转发给 `endpoint` 上的常驻实例：握手版本一致后发 `OpenSettings`，等到 `Opened` 才算成功；
/// 收到 `Error`、版本不一致、连接关闭或在 `timeout` 内没有回复时返回原因。读在辅助线程进行，对端连而不答也能超时。
pub fn forward_open_settings(endpoint: &str, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    let (mut tx, mut rx) = crate::connect_timeout(endpoint, timeout).map_err(|e| e.to_string())?;
    tx.send(&ClientMsg::Hello {
        protocol: PROTOCOL,
        role: Role::Launcher,
    })
    .map_err(|e| e.to_string())?;
    let (msg_tx, msg_rx) = mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(Some(m)) = rx.recv::<ServerMsg>() {
            if msg_tx.send(m).is_err() {
                return;
            }
        }
    });
    let next = || {
        msg_rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| format!("{} 秒内没有回复或连接已关闭", timeout.as_secs_f64()))
    };
    match next()? {
        ServerMsg::Hello { protocol } if protocol == PROTOCOL => {}
        ServerMsg::Hello { protocol } => return Err(format!("版本不一致（对方协议 {protocol}）")),
        other => return Err(format!("意外的回复：{other:?}")),
    }
    tx.send(&ClientMsg::OpenSettings)
        .map_err(|e| e.to_string())?;
    match next()? {
        ServerMsg::Opened => Ok(()),
        ServerMsg::Error { message } => Err(message),
        other => Err(format!("意外的回复：{other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 在临时地址上起一个按 `reply` 应答的假服务端。
    fn fake_server(name: &str, reply: fn(ClientMsg) -> Vec<ServerMsg>) -> String {
        let dir =
            std::env::temp_dir().join(format!("tabtile-app-bridge-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ep = crate::endpoint_for(&dir.join("config.json"));
        let listener = crate::listen(&ep).unwrap_or_else(|_| panic!("listen"));
        std::thread::spawn(move || {
            let (mut tx, mut rx) = listener.accept().unwrap();
            while let Ok(Some(m)) = rx.recv::<ClientMsg>() {
                for r in reply(m) {
                    let _ = tx.send(&r);
                }
            }
            // 读到结束后保持连接一段时间，模拟连而不答。
            std::thread::sleep(Duration::from_secs(10));
            drop(listener);
        });
        ep
    }

    #[test]
    fn launcher_requires_opened() {
        let ok = fake_server("ok", |m| match m {
            ClientMsg::Hello { .. } => vec![ServerMsg::Hello { protocol: PROTOCOL }],
            ClientMsg::OpenSettings => vec![ServerMsg::Opened],
            _ => vec![],
        });
        assert_eq!(forward_open_settings(&ok, Duration::from_secs(3)), Ok(()));
        let old = fake_server("old", |_| {
            vec![ServerMsg::Hello {
                protocol: PROTOCOL + 1,
            }]
        });
        assert!(forward_open_settings(&old, Duration::from_secs(3)).is_err());
        let silent = fake_server("silent", |m| match m {
            ClientMsg::Hello { .. } => vec![ServerMsg::Hello { protocol: PROTOCOL }],
            _ => vec![],
        });
        let started = Instant::now();
        assert!(forward_open_settings(&silent, Duration::from_secs(3)).is_err());
        let took = started.elapsed();
        assert!(
            took >= Duration::from_secs(2) && took < Duration::from_secs(4),
            "{took:?}"
        );
        let refused = fake_server("refused", |m| match m {
            ClientMsg::Hello { .. } => vec![ServerMsg::Hello { protocol: PROTOCOL }],
            _ => vec![ServerMsg::Error {
                message: "无法打开设置：找不到".into(),
            }],
        });
        assert_eq!(
            forward_open_settings(&refused, Duration::from_secs(3)),
            Err("无法打开设置：找不到".into())
        );
    }
}
