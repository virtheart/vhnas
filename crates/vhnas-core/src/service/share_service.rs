//! 分享服务：创建 / 校验 / 过期清理。

use crate::db::{schema, Db};
use crate::error::CoreError;
use crate::service::auth::AuthService;
use crate::service::storage_service::StorageService;
use crate::util::path_guard::PathGuard;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 分享服务。
pub struct ShareService {
    db: Arc<Db>,
    storage: Arc<StorageService>,
}

impl ShareService {
    /// 构建。
    #[must_use]
    pub fn new(db: Arc<Db>, storage: Arc<StorageService>) -> Self {
        Self { db, storage }
    }

    /// 创建分享。
    ///
    /// # Errors
    /// 路径不存在 / 参数非法 / DB 失败时返回错误。
    pub fn create(
        &self,
        root_id: &str,
        rel: &str,
        expires_in_secs: Option<u64>,
        password: Option<&str>,
    ) -> Result<schema::ShareRecord, CoreError> {
        let root = self.storage.root(root_id).ok_or(CoreError::NotFound)?;
        let full = PathGuard::resolve_existing(Path::new(&root.path), rel)?;
        let rel = PathGuard::normalize(rel)?;
        if rel.is_empty() {
            return Err(CoreError::BadRequest("不能分享根目录".into()));
        }
        let token = Self::gen_token();
        let record = schema::ShareRecord {
            token,
            root_id: root_id.to_string(),
            rel_path: rel,
            is_dir: full.is_dir(),
            password_hash: match password {
                Some(p) if !p.is_empty() => Some(AuthService::hash_password(p)?),
                _ => None,
            },
            expires_at: expires_in_secs.map(|s| now_secs() + s),
            created_at: now_secs(),
        };
        self.db.put_json(&schema::SHARES, &record.token, &record)?;
        Ok(record)
    }

    /// 分享列表。
    ///
    /// # Errors
    /// DB 失败时返回错误。
    pub fn list(&self) -> Result<Vec<schema::ShareRecord>, CoreError> {
        let rows = self.db.iter_table(&schema::SHARES)?;
        let mut out: Vec<schema::ShareRecord> = rows
            .iter()
            .filter_map(|(_, raw)| serde_json::from_str(raw).ok())
            .collect();
        out.sort_by_key(|s| std::cmp::Reverse(s.created_at));
        Ok(out)
    }

    /// 按 token 取分享（校验过期；过期自动清理并返回 None）。
    ///
    /// # Errors
    /// DB 失败时返回错误。
    pub fn get_valid(&self, token: &str) -> Result<Option<schema::ShareRecord>, CoreError> {
        let Some(rec): Option<schema::ShareRecord> = self.db.get_json(&schema::SHARES, token)? else {
            return Ok(None);
        };
        if let Some(exp) = rec.expires_at {
            if now_secs() >= exp {
                self.db.delete_key(&schema::SHARES, token)?;
                return Ok(None);
            }
        }
        Ok(Some(rec))
    }

    /// 校验提取码。
    #[must_use]
    pub fn check_password(rec: &schema::ShareRecord, password: &str) -> bool {
        match &rec.password_hash {
            None => true,
            Some(phc) => AuthService::verify_password(password, phc),
        }
    }

    /// 撤销分享。
    ///
    /// # Errors
    /// 不存在时返回 NotFound。
    pub fn revoke(&self, token: &str) -> Result<(), CoreError> {
        let existed: Option<schema::ShareRecord> = self.db.get_json(&schema::SHARES, token)?;
        if existed.is_none() {
            return Err(CoreError::NotFound);
        }
        self.db.delete_key(&schema::SHARES, token)
    }

    /// 清理全部过期分享（后台周期调用）。
    ///
    /// # Errors
    /// DB 失败时返回错误。
    pub fn sweep_expired(&self) -> Result<u32, CoreError> {
        let now = now_secs();
        let rows = self.db.iter_table(&schema::SHARES)?;
        let mut removed = 0u32;
        for (key, raw) in rows {
            if let Ok(rec) = serde_json::from_str::<schema::ShareRecord>(&raw) {
                if let Some(exp) = rec.expires_at {
                    if now >= exp {
                        self.db.delete_key(&schema::SHARES, &key)?;
                        removed += 1;
                    }
                }
            }
        }
        Ok(removed)
    }

    /// 生成 8 位 url-safe token。
    fn gen_token() -> String {
        const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
        let mut buf = [0u8; 8];
        rand::rng().fill_bytes(&mut buf);
        buf.iter()
            .map(|b| ALPHABET[(*b as usize) % ALPHABET.len()] as char)
            .collect()
    }
}

// rand 封装：复用 rand_core 的 OsRng（argon2 传递依赖，不新增编译单元）。
mod rand {
    pub use rand_core::OsRng;
    pub use rand_core::RngCore;

    /// 轻量封装：带快捷 fill_bytes 的随机源。
    pub struct Rng(OsRng);

    /// OsRng 实例。
    pub fn rng() -> Rng {
        Rng(OsRng)
    }

    impl Rng {
        /// 填充字节。
        pub fn fill_bytes(&mut self, dest: &mut [u8]) {
            RngCore::fill_bytes(&mut self.0, dest)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(tag: &str) -> (std::path::PathBuf, ShareService, String, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("vhnas_share_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("t.redb");
        {
            let raw = redb::Database::create(&db_path).unwrap();
            crate::db::migrate::run_migrations(&raw).unwrap();
        }
        let db = Arc::new(Db::open(&db_path).unwrap());
        let storage = Arc::new(StorageService::new(db.clone()).unwrap());
        let store = dir.join("store");
        std::fs::create_dir_all(&store).unwrap();
        let root = storage.add_root(store.to_str().unwrap(), "s").unwrap();
        std::fs::write(store.join("a.txt"), b"data").unwrap();
        (dir, ShareService::new(db, storage), root.id, store)
    }

    #[test]
    fn create_get_revoke() {
        let (dir, svc, root_id, _store) = setup("cgr");
        let rec = svc.create(&root_id, "a.txt", Some(3600), Some("1234")).unwrap();
        assert_eq!(rec.token.len(), 8);

        // 有效 + 提取码正确
        let got = svc.get_valid(&rec.token).unwrap().unwrap();
        assert!(ShareService::check_password(&got, "1234"));
        assert!(!ShareService::check_password(&got, "wrong"));

        // 撤销后取不到
        svc.revoke(&rec.token).unwrap();
        assert!(svc.get_valid(&rec.token).unwrap().is_none());
        assert!(svc.revoke(&rec.token).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn expiry_swept() {
        let (dir, svc, root_id, _store) = setup("exp");
        // 已过期（过去时间）：create 用 expires_in，无法直接造过去时间 → 手工写库
        let rec = svc.create(&root_id, "a.txt", Some(1), None).unwrap();
        // 等待过期（1 秒）
        std::thread::sleep(std::time::Duration::from_millis(1300));
        assert!(svc.get_valid(&rec.token).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
