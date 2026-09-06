//! ConnRegistry：全协议连接登记表（架构 §1.8）。
//!
//! HTTP/WebDAV 请求级连接由日志中间件登记（请求结束移除）、SFTP 由 session 层
//! 登记、SMB 由服务装配层登记。`/api/system/status` 与未来"强制断开"能力共用。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// 协议类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Http,
    WebDav,
    Sftp,
    Smb,
}

impl Protocol {
    /// 全部协议枚举（分组统计用）。
    pub const ALL: [Protocol; 4] = [Protocol::Http, Protocol::WebDav, Protocol::Sftp, Protocol::Smb];

    /// 展示名。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Protocol::Http => "HTTP",
            Protocol::WebDav => "WebDAV",
            Protocol::Sftp => "SFTP",
            Protocol::Smb => "SMB",
        }
    }
}

/// 单条连接信息。
#[derive(Debug, Clone)]
pub struct ConnEntry {
    pub protocol: Protocol,
    /// 对端 IP（本地回环为 127.0.0.1）。
    pub peer_ip: String,
    /// 连接建立时刻（Unix 秒）。
    pub connected_at: u64,
    /// 附加说明（用户名 / 请求行等）。
    pub label: String,
}

/// 连接登记表。id 自增；`register` 返回句柄 id，`unregister(id)` 移除。
pub struct ConnRegistry {
    next_id: AtomicU64,
    conns: Mutex<HashMap<u64, ConnEntry>>,
}

impl ConnRegistry {
    /// 构建空表。
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            conns: Mutex::new(HashMap::new()),
        }
    }

    /// 登记一条连接，返回取消登记用的 id。
    pub fn register(&self, entry: ConnEntry) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.conns
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id, entry);
        id
    }

    /// 移除登记（连接结束）。
    pub fn unregister(&self, id: u64) {
        self.conns
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&id);
    }

    /// 当前活跃连接快照（按协议分组展示用）。
    #[must_use]
    pub fn snapshot(&self) -> Vec<(u64, ConnEntry)> {
        let map = self.conns.lock().unwrap_or_else(|p| p.into_inner());
        let mut out: Vec<(u64, ConnEntry)> = map.iter().map(|(k, v)| (*k, v.clone())).collect();
        out.sort_by_key(|(id, _)| *id);
        out
    }

    /// 按协议统计活跃连接数。
    #[must_use]
    pub fn count_by(&self, protocol: Protocol) -> usize {
        self.conns
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .filter(|e| e.protocol == protocol)
            .count()
    }
}

impl Default for ConnRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// 当前 Unix 秒（登记默认时间戳用）。
#[must_use]
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_unregister_and_counts() {
        let reg = ConnRegistry::new();
        let a = reg.register(ConnEntry {
            protocol: Protocol::Sftp,
            peer_ip: "127.0.0.1".into(),
            connected_at: now_secs(),
            label: "admin".into(),
        });
        let b = reg.register(ConnEntry {
            protocol: Protocol::Smb,
            peer_ip: "192.168.1.5".into(),
            connected_at: now_secs(),
            label: String::new(),
        });
        assert_eq!(reg.count_by(Protocol::Sftp), 1);
        assert_eq!(reg.count_by(Protocol::Smb), 1);
        assert_eq!(reg.snapshot().len(), 2);
        reg.unregister(a);
        reg.unregister(b);
        assert!(reg.snapshot().is_empty());
        // 重复 unregister 幂等
        reg.unregister(a);
        assert_eq!(reg.count_by(Protocol::Sftp), 0);
    }

    #[test]
    fn ids_increase() {
        let reg = ConnRegistry::new();
        let e = || ConnEntry {
            protocol: Protocol::Http,
            peer_ip: "127.0.0.1".into(),
            connected_at: 0,
            label: String::new(),
        };
        let a = reg.register(e());
        let b = reg.register(e());
        assert!(b > a);
    }
}
