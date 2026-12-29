//! 检查新版本：版本号比较、GitHub 最新发布响应的解析、是否到期，以及检查记录 `update.json` 的格式。

use std::fmt;

use serde_json::{Map, Value};

use crate::app_info::REPO_URL;

/// 常驻程序启动后第一次判断是否检查的延迟（毫秒）。
pub const FIRST_CHECK_MS: u32 = 60_000;
/// 之后每次判断的间隔（毫秒）：每小时一次，只有到期才真正请求。
pub const TICK_MS: u32 = 3_600_000;
/// 两次成功检查之间至少相隔的秒数（一天）。
pub const INTERVAL_SECS: u64 = 86_400;
/// 两次请求之间至少相隔的秒数（含失败后重试，跨重启生效）：比每小时的判断间隔短一分钟，
/// 定时器略早到点时不会跳过一轮。
pub const RETRY_SECS: u64 = TICK_MS as u64 / 1_000 - 60;

/// 正式发布的版本号 `主.次.修订`，按三段数字依次比较。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u64, pub u64, pub u64);

impl fmt::Display for Version {
    /// 显示为 `1.2.3`，不带 `v`。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// 解析发布标签：去掉一个可选的前导 `v` 后必须恰为三段非空的十进制数字；预发布后缀等其他形式返回 `None`。
pub fn parse_version(tag: &str) -> Option<Version> {
    let text = tag.strip_prefix('v').unwrap_or(tag);
    let mut parts = text.split('.').map(|p| {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        p.parse::<u64>().ok()
    });
    let v = Version(parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(v)
}

/// 从 GitHub“最新发布”接口的响应里取 `tag_name`；不是对象或该字段不是字符串时返回 `None`。
pub fn parse_latest_tag(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    Some(value.get("tag_name")?.as_str()?.to_owned())
}

/// 本仓库“最新正式发布”的接口地址（不含草稿与预发布）。
pub fn api_url() -> String {
    let repo = REPO_URL.trim_start_matches("https://github.com/");
    format!("https://api.github.com/repos/{repo}/releases/latest")
}

/// 返回随构建嵌入的更新公钥，去掉文件首尾空白后交给更新库。
pub fn public_key() -> &'static str {
    include_str!("../../../packaging/update-public-key.txt").trim()
}

/// 返回平台 `platform`（`macos` 或 `windows`）最新正式版的更新清单地址。
pub fn appcast_url(platform: &str) -> String {
    format!("{REPO_URL}/releases/latest/download/appcast-{platform}.xml")
}

/// Windows 更新检查与窗口分别结束，两者都结束后才能启动下一次检查。
#[derive(Default)]
pub struct CheckGate {
    /// 关闭检查窗口不会取消正在获取的清单。
    checking: bool,
    /// 有更新时窗口会一直保留到用户关窗或开始安装。
    window_open: bool,
}

impl CheckGate {
    /// 创建没有在途检查和窗口的空闲状态。
    pub const fn new() -> CheckGate {
        CheckGate {
            checking: false,
            window_open: false,
        }
    }

    /// 空闲时为本次检查和窗口占位并返回 true，否则保持原状并返回 false。
    pub fn try_start(&mut self) -> bool {
        if self.checking || self.window_open {
            return false;
        }
        self.checking = true;
        self.window_open = true;
        true
    }

    /// 发现新版时库会显示更新窗口，即使用户已关闭先前的检查窗口。
    pub fn found(&mut self) {
        self.checking = false;
        self.window_open = true;
    }

    /// 无更新或检查失败时，结果不会重新打开已关闭的窗口。
    pub fn finished(&mut self) {
        self.checking = false;
    }

    /// 记录窗口已关闭，保留尚未结束的检查。
    pub fn closed(&mut self) {
        self.window_open = false;
    }
}

/// 标签 `tag` 对应的本仓库发布页；只用本仓库地址拼出，不采用响应里给的网址。
pub fn release_page(tag: &str) -> String {
    format!("{REPO_URL}/releases/tag/{tag}")
}

/// 现在（Unix 秒）是否该检查：距上次成功满 `INTERVAL_SECS`，且距上次请求满 `RETRY_SECS`。
/// 没有记录的时间按已满处理；记录时间晚于现在（系统时钟被往回调）也按已满处理。
pub fn due(now: u64, record: &Record) -> bool {
    let elapsed = |since: Option<u64>, secs: u64| since.is_none_or(|t| t > now || now - t >= secs);
    elapsed(record.last_check, INTERVAL_SECS) && elapsed(record.last_attempt, RETRY_SECS)
}

/// 检查记录，保存在配置目录的 `update.json`。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Record {
    /// 上次成功检查的时间（Unix 秒）。
    pub last_check: Option<u64>,
    /// 上次发出请求的时间（Unix 秒），不论成败；用于失败后跨重启限频。
    pub last_attempt: Option<u64>,
    /// 上次看到的最新发布标签原文，如 `v1.1.0`。
    pub latest: Option<String>,
    /// 已经弹过通知的发布标签原文。
    pub notified: Option<String>,
    /// 用户在更新窗口跳过的版本，可能高于每日检查缓存的版本。
    pub skipped: Option<String>,
}

/// 解析 `update.json`：整体不是 JSON 对象时返回空记录，单个字段类型不对只丢该字段。
pub fn parse_record(text: &str) -> Record {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(text) else {
        return Record::default();
    };
    let text = |key: &str| map.get(key).and_then(Value::as_str).map(str::to_owned);
    Record {
        last_check: map.get("last_check").and_then(Value::as_u64),
        last_attempt: map.get("last_attempt").and_then(Value::as_u64),
        latest: text("latest"),
        notified: text("notified"),
        skipped: text("skipped"),
    }
}

/// 序列化检查记录；没有值的字段不写。
pub fn record_json(r: &Record) -> String {
    let mut map = Map::new();
    if let Some(t) = r.last_check {
        map.insert("last_check".into(), t.into());
    }
    if let Some(t) = r.last_attempt {
        map.insert("last_attempt".into(), t.into());
    }
    if let Some(tag) = &r.latest {
        map.insert("latest".into(), tag.as_str().into());
    }
    if let Some(tag) = &r.notified {
        map.insert("notified".into(), tag.as_str().into());
    }
    if let Some(version) = &r.skipped {
        map.insert("skipped".into(), version.as_str().into());
    }
    Value::Object(map).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 传给更新库的公钥是 32 字节的标准 Base64 编码，不带文件末尾的换行。
    #[test]
    fn public_key_is_trimmed_32_bytes() {
        let key = public_key();
        assert_eq!(key.len(), 44);
        let data = key.strip_suffix('=').unwrap();
        assert!(
            data.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
        );
    }

    /// 两个平台各取最新正式发布里的固定清单。
    #[test]
    fn appcast_url_points_to_latest_asset() {
        assert_eq!(
            appcast_url("macos"),
            "https://github.com/Jason213/TabTile/releases/latest/download/appcast-macos.xml"
        );
        assert_eq!(
            appcast_url("windows"),
            "https://github.com/Jason213/TabTile/releases/latest/download/appcast-windows.xml"
        );
    }

    /// 跳过版本按原文往返，旧记录和字段类型错误时保持缺省。
    #[test]
    fn record_round_trips_skipped() {
        let json = r#"{"skipped":"1.2.0"}"#;
        let record = parse_record(json);
        assert_eq!(record.skipped.as_deref(), Some("1.2.0"));
        assert_eq!(record_json(&record), json);
        assert_eq!(record_json(&parse_record("{}")), "{}");
        assert_eq!(parse_record(r#"{"skipped":false}"#).skipped, None);
    }

    /// 有更新、无更新和出错都要等用户关窗才可再次检查。
    #[test]
    fn check_gate_blocks_until_result_and_close() {
        let mut gate = CheckGate::new();
        assert!(gate.try_start());
        assert!(!gate.try_start());
        gate.found();
        assert!(!gate.try_start());
        gate.closed();
        assert!(gate.try_start());
        gate.finished();
        assert!(!gate.try_start());
        gate.closed();
        assert!(gate.try_start());
    }

    /// 检查中关窗不会取消请求，结果返回前不能再发一次。
    #[test]
    fn check_gate_close_before_result_keeps_blocking() {
        let mut gate = CheckGate::default();
        assert!(gate.try_start());
        gate.closed();
        assert!(!gate.try_start());
        gate.finished();
        assert!(gate.try_start());
    }

    /// 先关窗后发现更新时，库会再次显示窗口，须等新窗口关闭。
    #[test]
    fn check_gate_reopened_window_blocks_again() {
        let mut gate = CheckGate::new();
        assert!(gate.try_start());
        gate.closed();
        gate.found();
        assert!(!gate.try_start());
        gate.closed();
        assert!(gate.try_start());
    }

    /// 去掉可选的 `v` 后按三段数字比较，显示为 `主.次.修订`。
    #[test]
    fn parse_version_accepts_triplets_with_optional_v() {
        assert_eq!(parse_version("v1.2.3"), Some(Version(1, 2, 3)));
        assert_eq!(parse_version("10.0.0"), Some(Version(10, 0, 0)));
        assert!(Version(1, 10, 0) > Version(1, 9, 9));
        assert_eq!(Version(1, 1, 0).to_string(), "1.1.0");
    }

    /// 预发布、非三段或含非数字的标签都不算版本，不会被当成新版本。
    #[test]
    fn parse_version_rejects_non_triplets() {
        for t in [
            "v1.1.0-beta.1",
            "release-2",
            "1.1",
            "1.2.3.4",
            "01.2.3x",
            "",
            "v",
            "1..3",
        ] {
            assert_eq!(parse_version(t), None, "{t}");
        }
    }

    /// 只取 `tag_name`，不理会响应里的其他网址。
    #[test]
    fn latest_tag_comes_from_tag_name_only() {
        assert_eq!(
            parse_latest_tag(r#"{"tag_name":"v1.1.0","html_url":"https://evil.example"}"#)
                .as_deref(),
            Some("v1.1.0")
        );
        assert_eq!(parse_latest_tag(r#"{"message":"Not Found"}"#), None);
        assert_eq!(parse_latest_tag("not json"), None);
        assert_eq!(parse_latest_tag(r#"{"tag_name":5}"#), None);
    }

    /// 请求地址与发布页都指向本仓库。
    #[test]
    fn urls_point_at_this_repository() {
        assert_eq!(
            api_url(),
            "https://api.github.com/repos/Jason213/TabTile/releases/latest"
        );
        assert_eq!(
            release_page("v1.1.0"),
            "https://github.com/Jason213/TabTile/releases/tag/v1.1.0"
        );
    }

    /// 从未成功、满一天或系统时钟回拨时到期。
    #[test]
    fn due_after_a_day_or_clock_rollback() {
        let ok = |t| Record {
            last_check: Some(t),
            ..Record::default()
        };
        assert!(due(1_000, &Record::default()));
        assert!(!due(1_000 + INTERVAL_SECS - 1, &ok(1_000)));
        assert!(due(1_000 + INTERVAL_SECS, &ok(1_000)));
        assert!(due(500, &ok(1_000)), "系统时钟回拨视为到期");
    }

    /// 请求过（不论成败）之后约一小时内不再请求；尝试时间晚于现在（时钟回拨）视为已满。
    #[test]
    fn retry_waits_about_an_hour_after_an_attempt() {
        let tried = |t| Record {
            last_attempt: Some(t),
            ..Record::default()
        };
        assert!(!due(1_000 + RETRY_SECS - 1, &tried(1_000)));
        assert!(due(1_000 + RETRY_SECS, &tried(1_000)));
        assert!(due(500, &tried(1_000)), "系统时钟回拨视为到期");
        assert!(
            RETRY_SECS < u64::from(TICK_MS) / 1_000,
            "每小时的判断不会被跳过"
        );
    }

    /// 记录可往返；整体损坏按空记录，单个字段类型不对只丢该字段。
    #[test]
    fn record_round_trips_and_tolerates_garbage() {
        let r = Record {
            last_check: Some(7),
            last_attempt: Some(6),
            latest: Some("v1.1.0".into()),
            notified: None,
            skipped: None,
        };
        assert_eq!(parse_record(&record_json(&r)), r);
        assert!(!record_json(&r).contains("notified"));
        assert_eq!(parse_record("{oops"), Record::default());
        assert_eq!(
            parse_record(r#"{"last_check":"x","latest":"v2.0.0"}"#),
            Record {
                latest: Some("v2.0.0".into()),
                ..Record::default()
            }
        );
    }
}
