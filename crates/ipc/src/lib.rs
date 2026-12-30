//! 设置进程与常驻进程之间的消息定义与本地连接。

mod launcher;
pub mod msg;
pub mod transport;

pub use launcher::forward_open_settings;
pub use msg::*;
pub use transport::*;
