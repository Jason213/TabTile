//! 常驻进程一侧的 IPC：接收线程把各连接的消息放进入站队列并唤醒主线程，发送线程负责全部写出，
//! 主线程只取队列、只把出站消息放进通道，从不直接读写套接字（设置进程卡住时不会连带快捷键失灵）。

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use tabtile_ipc::{ClientMsg, ServerMsg};

/// 入站事件：某个连接发来的消息，或连接断开。
#[derive(Debug, PartialEq)]
pub enum Inbound {
    Msg { conn: u64, msg: ClientMsg },
    Disconnected { conn: u64 },
}

/// 发送线程的指令。消息装箱：状态消息较大（含整份配置与显示器列表），不让每条指令都占那么大。
enum Out {
    Register(u64, tabtile_ipc::Sender),
    Msg(u64, Box<ServerMsg>),
    Close(u64),
}

/// 主线程持有的 IPC 端点。
pub struct Bridge {
    inbox: Arc<Mutex<VecDeque<Inbound>>>,
    out: Option<mpsc::Sender<Out>>,
    endpoint: Option<String>,
    /// 没有连接（`detached`）时发出的消息与关闭的连接，只供单元测试检查。
    sent: Mutex<Vec<(u64, ServerMsg)>>,
    closed: Mutex<Vec<u64>>,
}

impl Bridge {
    /// 在已监听的地址上启动接收线程（每个连接一个读线程）与发送线程。
    pub fn start(listener: tabtile_ipc::Listener, endpoint: String) -> Bridge {
        let inbox: Arc<Mutex<VecDeque<Inbound>>> = Arc::default();
        let (out_tx, out_rx) = mpsc::channel::<Out>();
        std::thread::spawn(move || {
            let mut conns: HashMap<u64, tabtile_ipc::Sender> = HashMap::new();
            for cmd in out_rx {
                match cmd {
                    Out::Register(conn, tx) => {
                        conns.insert(conn, tx);
                    }
                    Out::Msg(conn, msg) => {
                        if let Some(tx) = conns.get_mut(&conn)
                            && tx.send(msg.as_ref()).is_err()
                        {
                            conns.remove(&conn);
                        }
                    }
                    Out::Close(conn) => {
                        conns.remove(&conn);
                    }
                }
            }
        });
        let accept_inbox = inbox.clone();
        let accept_out = out_tx.clone();
        std::thread::spawn(move || {
            let mut next = 0u64;
            loop {
                let (tx, mut rx) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(e) => {
                        log::warn!("ipc: accept 失败：{e}");
                        continue;
                    }
                };
                next += 1;
                let conn = next;
                if accept_out.send(Out::Register(conn, tx)).is_err() {
                    return;
                }
                let inbox = accept_inbox.clone();
                std::thread::spawn(move || {
                    let push = |i: Inbound| {
                        inbox.lock().unwrap_or_else(|e| e.into_inner()).push_back(i);
                        tabtile_platform::wake_ipc();
                    };
                    loop {
                        match rx.recv::<ClientMsg>() {
                            Ok(Some(msg)) => push(Inbound::Msg { conn, msg }),
                            Ok(None) | Err(_) => {
                                push(Inbound::Disconnected { conn });
                                return;
                            }
                        }
                    }
                });
            }
        });
        Bridge {
            inbox,
            out: Some(out_tx),
            endpoint: Some(endpoint),
            sent: Mutex::default(),
            closed: Mutex::default(),
        }
    }

    /// 没有连接的端点：IPC 不可用时（`endpoint` 为 `None`）与单元测试用。
    pub fn detached(endpoint: Option<String>) -> Bridge {
        Bridge {
            inbox: Arc::default(),
            out: None,
            endpoint,
            sent: Mutex::default(),
            closed: Mutex::default(),
        }
    }

    /// 设置进程连接用的地址；IPC 不可用时为 `None`。
    pub fn endpoint(&self) -> Option<&str> {
        self.endpoint.as_deref()
    }

    /// 取出全部入站事件。
    pub fn drain(&self) -> Vec<Inbound> {
        self.inbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect()
    }

    /// 发给连接 `conn`（只放进发送通道）。
    pub fn send(&self, conn: u64, msg: ServerMsg) {
        match &self.out {
            Some(out) => {
                let _ = out.send(Out::Msg(conn, Box::new(msg)));
            }
            None => self
                .sent
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((conn, msg)),
        }
    }

    /// 不再向 `conn` 发送，也不再处理它之后的消息（由调用方忽略）；对端自行断开后连接才真正关闭。
    pub fn close(&self, conn: u64) {
        match &self.out {
            Some(out) => {
                let _ = out.send(Out::Close(conn));
            }
            None => self
                .closed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(conn),
        }
    }

    #[cfg(test)]
    pub fn push(&self, i: Inbound) {
        self.inbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(i);
    }

    #[cfg(test)]
    pub fn take_sent(&self) -> Vec<(u64, ServerMsg)> {
        std::mem::take(&mut *self.sent.lock().unwrap_or_else(|e| e.into_inner()))
    }

    #[cfg(test)]
    pub fn closed(&self) -> Vec<u64> {
        self.closed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}
