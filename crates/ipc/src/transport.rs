//! 本地连接：macOS 为 Unix domain socket，Windows 为命名管道（`interprocess` 的 local socket）。
//! 地址由配置文件的身份路径决定，不同配置文件的实例互不干扰；访问控制沿用系统默认。

use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use interprocess::ConnectWaitMode;
use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{ConnectOptions, ListenerOptions, Name, Stream};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// 配置文件的身份路径：先取绝对路径，再规范化父目录（必要时创建）并接上文件名。
/// 与配置文件是否已存在无关；父目录经符号链接访问时得到同一结果。读写配置仍用调用方的原路径。
pub fn config_identity(config: &Path) -> io::Result<PathBuf> {
    let abs = std::path::absolute(config)?;
    let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("配置文件路径无效：{}", config.display()),
        ));
    };
    std::fs::create_dir_all(parent)?;
    Ok(std::fs::canonicalize(parent)?.join(name))
}

/// FNV-1a 64 位哈希。
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// 身份路径对应的 IPC 地址：macOS 为每用户临时目录下的 `tabtile-<哈希>.sock`，Windows 为管道名 `tabtile-<用户名>-<哈希>`。
pub fn endpoint_for(identity: &Path) -> String {
    let h = fnv1a(identity.as_os_str().as_encoded_bytes());
    #[cfg(unix)]
    return std::env::temp_dir()
        .join(format!("tabtile-{h:016x}.sock"))
        .to_string_lossy()
        .into_owned();
    #[cfg(windows)]
    return format!(
        "tabtile-{}-{h:016x}",
        std::env::var("USERNAME")
            .unwrap_or_default()
            .replace(['\\', '/'], "_")
    );
}

/// 地址对应的 local socket 名称。
fn name(endpoint: &str) -> io::Result<Name<'_>> {
    #[cfg(unix)]
    return Path::new(endpoint).to_fs_name::<interprocess::local_socket::GenericFilePath>();
    #[cfg(windows)]
    return std::ffi::OsStr::new(endpoint)
        .to_ns_name::<interprocess::local_socket::GenericNamespaced>();
}

/// 监听失败的原因。
#[derive(Debug)]
pub enum ListenError {
    /// 已有实例在这个地址上监听（连得上）。
    AlreadyRunning,
    Io(io::Error),
}

/// 监听中的地址。
pub struct Listener(interprocess::local_socket::Listener);

/// 在 `endpoint` 上监听。失败时先尝试连接：连得上为 `AlreadyRunning`；macOS 上该路径是当前用户所有的套接字文件、
/// 且连接被拒绝时视为上次异常退出留下的残留，删除后重试一次；其余情况返回 `Io`。
pub fn listen(endpoint: &str) -> Result<Listener, ListenError> {
    let create = || ListenerOptions::new().name(name(endpoint)?).create_sync();
    let err = match create() {
        Ok(l) => return Ok(Listener(l)),
        Err(e) => e,
    };
    match Stream::connect(name(endpoint).map_err(ListenError::Io)?) {
        Ok(_) => return Err(ListenError::AlreadyRunning),
        #[cfg(unix)]
        Err(c) if c.kind() == io::ErrorKind::ConnectionRefused && own_socket(endpoint) => {
            std::fs::remove_file(endpoint).map_err(ListenError::Io)?;
            return create().map(Listener).map_err(ListenError::Io);
        }
        Err(_) => {}
    }
    Err(ListenError::Io(err))
}

/// 该路径是否为当前用户所有的套接字文件。
#[cfg(unix)]
fn own_socket(path: &str) -> bool {
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
    // SAFETY: geteuid 没有前置条件。
    let uid = unsafe { libc::geteuid() };
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket() && m.uid() == uid)
}

impl Listener {
    /// 阻塞等待下一个连接。
    pub fn accept(&self) -> io::Result<(Sender, Receiver)> {
        Ok(split(self.0.accept()?))
    }
}

/// 连接到 `endpoint`。
pub fn connect(endpoint: &str) -> io::Result<(Sender, Receiver)> {
    Ok(split(Stream::connect(name(endpoint)?)?))
}

/// 短请求连接到 `endpoint`，建连超时返回错误。macOS 上也限制单次读写，
/// 避免转发方等不到回复而返回后，读线程仍无限期持有连接。
pub fn connect_timeout(endpoint: &str, timeout: Duration) -> io::Result<(Sender, Receiver)> {
    let stream = ConnectOptions::new()
        .name(name(endpoint)?)
        .wait_mode(ConnectWaitMode::Timeout(timeout))
        .connect_sync()?;
    #[cfg(target_os = "macos")]
    {
        stream.set_recv_timeout(Some(timeout))?;
        stream.set_send_timeout(Some(timeout))?;
    }
    Ok(split(stream))
}

/// 把一个连接分成发送与接收两端（共享同一个流，`&Stream` 可读可写）。
/// 两端都丢弃后连接才关闭；只丢弃发送端不会让对端读到结束。
fn split(stream: Stream) -> (Sender, Receiver) {
    let shared = Arc::new(stream);
    (
        Sender(shared.clone()),
        Receiver(BufReader::new(Shared(shared))),
    )
}

/// 接收端持有的流。
struct Shared(Arc<Stream>);

impl Read for Shared {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&*self.0).read(buf)
    }
}

/// 连接的发送端：一条消息为一行 JSON。
pub struct Sender(Arc<Stream>);

impl Sender {
    pub fn send<T: Serialize>(&mut self, msg: &T) -> io::Result<()> {
        let mut line = serde_json::to_vec(msg).map_err(io::Error::other)?;
        line.push(b'\n');
        let mut stream = &*self.0;
        stream.write_all(&line)?;
        stream.flush()
    }
}

/// 连接的接收端。
pub struct Receiver(BufReader<Shared>);

impl Receiver {
    /// 等到对端关闭写入端；超出 `deadline` 或读取出错都不能确认退出。
    /// 退出期间旧协议可能推送本端无法解析的消息，只丢弃字节，不依赖消息格式。
    #[cfg(target_os = "macos")]
    pub fn wait_for_close(mut self, deadline: std::time::Instant) -> io::Result<()> {
        // macOS 上对端已关闭时再设置接收超时会返回 EINVAL；非阻塞读取仍能确认文件尾。
        self.0.get_ref().0.set_nonblocking(true)?;
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match self.0.fill_buf() {
                Ok([]) => return Ok(()),
                Ok(bytes) => {
                    let len = bytes.len();
                    self.0.consume(len);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(remaining.min(Duration::from_millis(25)));
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// 读下一条消息：对端关闭返回 `Ok(None)`；一行不是合法 JSON 返回 `InvalidData`。
    pub fn recv<T: DeserializeOwned>(&mut self) -> io::Result<Option<T>> {
        let mut line = String::new();
        if self.0.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        serde_json::from_str(&line)
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::msg::{ClientMsg, ServerMsg};
    use std::path::PathBuf;
    use tabtile_core::action::Action;
    use tabtile_core::binding::BindingTarget;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tabtile-ipc-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// IPC 地址带产品名前缀，便于在临时目录或管道列表里认出。
    #[test]
    fn endpoint_uses_product_prefix() {
        let e = endpoint_for(Path::new("/x"));
        #[cfg(unix)]
        assert!(
            Path::new(&e)
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("tabtile-")
        );
        #[cfg(windows)]
        assert!(e.starts_with("tabtile-"));
    }

    #[test]
    fn endpoint_stable_and_distinct() {
        let a = endpoint_for(Path::new("/x/a/config.json"));
        assert_eq!(a, endpoint_for(Path::new("/x/a/config.json")));
        assert_ne!(a, endpoint_for(Path::new("/x/b/config.json")));
        #[cfg(unix)]
        {
            assert!(a.ends_with(".sock"), "{a}");
            assert!(a.len() < 104, "{a}");
        }
    }

    #[test]
    fn identity_handles_bare_name_and_creation() {
        let d = tmp("identity");
        let abs = d.join("sub").join("config.json");
        let before = config_identity(&abs).unwrap();
        std::fs::write(&abs, "{}").unwrap();
        assert_eq!(config_identity(&abs).unwrap(), before, "创建前后相同");
        let cwd = std::env::current_dir().unwrap();
        std::env::set_current_dir(d.join("sub")).unwrap();
        let bare = config_identity(Path::new("config.json"));
        std::env::set_current_dir(cwd).unwrap();
        assert_eq!(bare.unwrap(), before, "只写文件名");
        #[cfg(unix)]
        {
            let link = d.join("link");
            std::os::unix::fs::symlink(d.join("sub"), &link).unwrap();
            assert_eq!(
                config_identity(&link.join("config.json")).unwrap(),
                before,
                "符号链接父目录"
            );
        }
    }

    fn endpoint(name: &str) -> String {
        endpoint_for(&tmp(name).join("config.json"))
    }

    #[test]
    fn round_trip_over_socket() {
        let ep = endpoint("round-trip");
        let listener = listen(&ep).unwrap_or_else(|_| panic!("listen"));
        let ep2 = ep.clone();
        let client = std::thread::spawn(move || {
            let (mut tx, mut rx) = connect(&ep2).unwrap();
            tx.send(&ClientMsg::Record {
                seq: 1,
                target: BindingTarget::Action(Action::MoveUp),
            })
            .unwrap();
            rx.recv::<ServerMsg>().unwrap()
        });
        let (mut tx, mut rx) = listener.accept().unwrap();
        let got: Option<ClientMsg> = rx.recv().unwrap();
        assert_eq!(
            got,
            Some(ClientMsg::Record {
                seq: 1,
                target: BindingTarget::Action(Action::MoveUp)
            })
        );
        tx.send(&ServerMsg::Raise { page: None }).unwrap();
        assert_eq!(
            client.join().unwrap(),
            Some(ServerMsg::Raise { page: None })
        );
    }

    #[test]
    fn eof_is_none() {
        let ep = endpoint("eof");
        let listener = listen(&ep).unwrap_or_else(|_| panic!("listen"));
        let ep2 = ep.clone();
        let client = std::thread::spawn(move || drop(connect(&ep2).unwrap()));
        let (_tx, mut rx) = listener.accept().unwrap();
        client.join().unwrap();
        assert_eq!(rx.recv::<ClientMsg>().unwrap(), None);
    }

    #[test]
    fn second_listen_reports_already_running() {
        let ep = endpoint("second");
        let _first = listen(&ep).unwrap_or_else(|_| panic!("listen"));
        assert!(matches!(listen(&ep), Err(ListenError::AlreadyRunning)));
    }

    #[cfg(unix)]
    #[test]
    fn stale_socket_reclaimed() {
        let ep = endpoint("stale");
        let stale = std::os::unix::net::UnixListener::bind(&ep).unwrap();
        drop(stale);
        assert!(Path::new(&ep).exists(), "残留的套接字文件");
        assert!(listen(&ep).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn regular_file_not_removed() {
        let ep = endpoint("regular");
        std::fs::write(&ep, "x").unwrap();
        assert!(matches!(listen(&ep), Err(ListenError::Io(_))));
        assert_eq!(std::fs::read_to_string(&ep).unwrap(), "x");
    }
}
