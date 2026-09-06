//! redb 持久化封装。
//!
//! 职责：数据库打开 / 表句柄 / JSON 值读写 / 写事务串行化。
//! 所有记录值统一为 JSON 字符串，键为原生类型。

pub mod migrate;
pub mod schema;

/// redb `Database` 的透传别名：bin 层不直接依赖 redb crate，
/// 需要操作底层 `Db::raw()` 时使用本别名（如 META 标记写入）。
pub type DatabaseAlias = redb::Database;

use crate::error::{map_internal, CoreError};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use std::path::Path;
use std::sync::Mutex;

/// 数据库封装。内部串行化写事务（redb 单写者模型的显式守护）。
pub struct Db {
    db: Database,
    /// 写锁：保证进程内写事务串行，避免 WriteTransaction 冲突 panic。
    write_lock: Mutex<()>,
}

impl Db {
    /// 打开（不存在则创建）数据库文件。
    pub fn open(path: &Path) -> Result<Self, CoreError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let db = map_internal(Database::create(path))?;
        Ok(Self {
            db,
            write_lock: Mutex::new(()),
        })
    }

    /// 读取 JSON 值；键不存在返回 `Ok(None)`，解析失败视为损坏回落 `None` 并告警。
    pub fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        table: &TableDefinition<'static, &'static str, &'static str>,
        key: &str,
    ) -> Result<Option<T>, CoreError> {
        let read_txn = map_internal(self.db.begin_read())?;
        let table = map_internal(read_txn.open_table(*table))?;
        match map_internal(table.get(key))? {
            Some(raw) => {
                let val = raw.value();
                match serde_json::from_str(val) {
                    Ok(v) => Ok(Some(v)),
                    Err(e) => {
                        tracing::warn!(target: "vhnas::db", key, "记录解析失败，回落默认值：{e}");
                        Ok(None)
                    }
                }
            }
            None => Ok(None),
        }
    }

    /// 写入 JSON 值（串行化写事务）。
    pub fn put_json<T: serde::Serialize>(
        &self,
        table: &TableDefinition<'static, &'static str, &'static str>,
        key: &str,
        value: &T,
    ) -> Result<(), CoreError> {
        let raw = serde_json::to_string(value)
            .map_err(|e| CoreError::Internal(format!("序列化失败：{e}")))?;
        let _guard = self.write_lock.lock().unwrap_or_else(|p| p.into_inner());
        let write_txn = map_internal(self.db.begin_write())?;
        {
            let mut table = map_internal(write_txn.open_table(*table))?;
            map_internal(table.insert(key, raw.as_str()))?;
        }
        map_internal(write_txn.commit())
    }

    /// 删除键（串行化写事务）。
    pub fn delete_key(
        &self,
        table: &TableDefinition<'static, &'static str, &'static str>,
        key: &str,
    ) -> Result<(), CoreError> {
        let _guard = self.write_lock.lock().unwrap_or_else(|p| p.into_inner());
        let write_txn = map_internal(self.db.begin_write())?;
        {
            let mut table = map_internal(write_txn.open_table(*table))?;
            map_internal(table.remove(key))?;
        }
        map_internal(write_txn.commit())
    }

    /// 以独占写事务执行任意操作（迁移等场景使用）。
    pub fn with_write_txn<F, T>(&self, f: F) -> Result<T, CoreError>
    where
        F: FnOnce(&redb::WriteTransaction) -> Result<T, CoreError>,
    {
        let _guard = self.write_lock.lock().unwrap_or_else(|p| p.into_inner());
        let write_txn = map_internal(self.db.begin_write())?;
        let result = f(&write_txn)?;
        map_internal(write_txn.commit())?;
        Ok(result)
    }

    /// 遍历表内全部键值（读事务）。
    pub fn iter_table(
        &self,
        table: &TableDefinition<'static, &'static str, &'static str>,
    ) -> Result<Vec<(String, String)>, CoreError> {
        let read_txn = map_internal(self.db.begin_read())?;
        let table = map_internal(read_txn.open_table(*table))?;
        let mut out = Vec::new();
        for row in map_internal(table.iter())? {
            let (k, v) = map_internal(row)?;
            out.push((k.value().to_string(), v.value().to_string()));
        }
        Ok(out)
    }

    /// u64 键表读取。
    pub fn get_json_u64<T: serde::de::DeserializeOwned>(
        &self,
        table: &TableDefinition<'static, u64, &'static str>,
        key: u64,
    ) -> Result<Option<T>, CoreError> {
        let read_txn = map_internal(self.db.begin_read())?;
        let table = map_internal(read_txn.open_table(*table))?;
        match map_internal(table.get(key))? {
            Some(raw) => match serde_json::from_str(raw.value()) {
                Ok(v) => Ok(Some(v)),
                Err(e) => {
                    tracing::warn!(target: "vhnas::db", key, "记录解析失败：{e}");
                    Ok(None)
                }
            },
            None => Ok(None),
        }
    }

    /// u64 键表写入。
    pub fn put_json_u64<T: serde::Serialize>(
        &self,
        table: &TableDefinition<'static, u64, &'static str>,
        key: u64,
        value: &T,
    ) -> Result<(), CoreError> {
        let raw = serde_json::to_string(value)
            .map_err(|e| CoreError::Internal(format!("序列化失败：{e}")))?;
        let _guard = self.write_lock.lock().unwrap_or_else(|p| p.into_inner());
        let write_txn = map_internal(self.db.begin_write())?;
        {
            let mut table = map_internal(write_txn.open_table(*table))?;
            map_internal(table.insert(key, raw.as_str()))?;
        }
        map_internal(write_txn.commit())
    }

    /// u64 键表删除。
    pub fn delete_u64(
        &self,
        table: &TableDefinition<'static, u64, &'static str>,
        key: u64,
    ) -> Result<(), CoreError> {
        let _guard = self.write_lock.lock().unwrap_or_else(|p| p.into_inner());
        let write_txn = map_internal(self.db.begin_write())?;
        {
            let mut table = map_internal(write_txn.open_table(*table))?;
            map_internal(table.remove(key))?;
        }
        map_internal(write_txn.commit())
    }

    /// u64 键表遍历。
    pub fn iter_u64_table(
        &self,
        table: &TableDefinition<'static, u64, &'static str>,
    ) -> Result<Vec<(u64, String)>, CoreError> {
        let read_txn = map_internal(self.db.begin_read())?;
        let table = map_internal(read_txn.open_table(*table))?;
        let mut out = Vec::new();
        for row in map_internal(table.iter())? {
            let (k, v) = map_internal(row)?;
            out.push((k.value(), v.value().to_string()));
        }
        Ok(out)
    }

    /// 内部只读访问（迁移等低层场景使用）。
    #[must_use]
    pub fn raw(&self) -> &Database {
        &self.db
    }
}

/// 供 bin 层执行迁移的打开-迁移-关闭一体封装。
///
/// bin 不直接依赖 redb：这里打开 → 迁移 → drop，然后 bin 再用 `Db::open` 正式打开。
pub mod db_open {
    use super::migrate;
    use crate::error::map_internal;
    use redb::Database;
    use std::path::Path;

    /// redb Database 的重导出（bin 层类型占位）。
    pub struct OpenDatabase {
        _inner: Database,
    }

    /// 打开数据库并执行迁移，随后关闭（迁移落盘持久）。
    ///
    /// # Errors
    /// 打开或迁移失败时返回错误。
    pub fn open(path: &Path) -> Result<OpenDatabase, crate::error::CoreError> {
        let db = map_internal(Database::create(path))?;
        migrate::run_migrations(&db)?;
        Ok(OpenDatabase { _inner: db })
    }
}
