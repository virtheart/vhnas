//! Schema 版本迁移框架。
//!
//! 升级流程：打开 DB → 读 schema_version → 顺序执行迁移步骤 → 记录新版本。
//! 每个迁移步骤在一个写事务内原子完成，失败自动回滚，DB 保持旧版本可重试。

use super::schema;
use crate::error::{map_internal, CoreError};
use redb::{Database, ReadableDatabase, TableDefinition};

/// 当前 schema 版本。
pub const CURRENT_SCHEMA_VERSION: u32 = 2;

/// 迁移步骤：从 target-1 版本升到 target。
type Migration = (u32, fn(&Database) -> Result<(), CoreError>);

/// 迁移步骤表。新增表 / 字段时追加步骤并递增 CURRENT_SCHEMA_VERSION。
const MIGRATIONS: &[Migration] = &[(1, migrate_v0_to_v1), (2, migrate_v1_to_v2)];

/// v0 → v1：创建全部初始表。
fn migrate_v0_to_v1(db: &Database) -> Result<(), CoreError> {
    let str_tables: [TableDefinition<'static, &'static str, &'static str>; 3] =
        [schema::META, schema::CONFIG, schema::SHARES];
    for t in str_tables {
        let write_txn = map_internal(db.begin_write())?;
        map_internal(write_txn.open_table(t))?;
        map_internal(write_txn.commit())?;
    }
    let u64_tables: [TableDefinition<'static, u64, &'static str>; 2] =
        [schema::USERS, schema::RECYCLE];
    for t in u64_tables {
        let write_txn = map_internal(db.begin_write())?;
        map_internal(write_txn.open_table(t))?;
        map_internal(write_txn.commit())?;
    }
    Ok(())
}

/// v1 → v2：v0.5 增量 —— 一个写事务内 open 全部 5 张新表
///（redb open 即建表，无存量数据转换：v0.1 无照片/备份），失败自动回滚可重试。
fn migrate_v1_to_v2(db: &Database) -> Result<(), CoreError> {
    let write_txn = map_internal(db.begin_write())?;
    // &str 键表
    for t in [
        schema::PHOTO_DIRS,
        schema::BACKUP_TASKS,
    ] {
        map_internal(write_txn.open_table(t))?;
    }
    // u64 键表
    map_internal(write_txn.open_table(schema::PHOTOS))?;
    // 复合键表：(u64,u64) 时间线索引 / (&str,u64) 备份执行记录
    map_internal(write_txn.open_table(schema::PHOTOS_TAKEN))?;
    map_internal(write_txn.open_table(schema::BACKUP_RUNS))?;
    map_internal(write_txn.commit())
}

/// 执行迁移：把 DB 从当前版本推进到 CURRENT_SCHEMA_VERSION。
pub fn run_migrations(db: &Database) -> Result<(), CoreError> {
    let current = read_meta_u32(db, schema::KEY_SCHEMA_VERSION).unwrap_or(0);
    if current >= CURRENT_SCHEMA_VERSION {
        tracing::debug!(target: "vhnas::db", version = current, "schema 已是最新");
        return Ok(());
    }
    for (target, step) in MIGRATIONS {
        if *target > current {
            tracing::info!(target: "vhnas::db", "迁移 schema：{} → {}", *target - 1, target);
            step(db)?;
            write_meta_u32(db, schema::KEY_SCHEMA_VERSION, *target)?;
        }
    }
    Ok(())
}

/// 读 META 表 u32 值。
pub fn read_meta_u32(db: &Database, key: &str) -> Option<u32> {
    let read_txn = db.begin_read().ok()?;
    let table = read_txn.open_table(schema::META).ok()?;
    let raw = table.get(key).ok()??;
    raw.value().parse().ok()
}

/// 写 META 表 u32 值（独立写事务）。
fn write_meta_u32(db: &Database, key: &str, value: u32) -> Result<(), CoreError> {
    let write_txn = map_internal(db.begin_write())?;
    {
        let mut table = map_internal(write_txn.open_table(schema::META))?;
        let val = value.to_string();
        map_internal(table.insert(key, val.as_str()))?;
    }
    map_internal(write_txn.commit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_db_migrates_to_current() {
        let dir = std::env::temp_dir().join(format!("vhnas_test_migrate_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("test.redb");
        let db = Database::create(&db_path).unwrap();
        run_migrations(&db).unwrap();
        assert_eq!(
            read_meta_u32(&db, schema::KEY_SCHEMA_VERSION),
            Some(CURRENT_SCHEMA_VERSION)
        );
        // 幂等：再次执行不报错
        run_migrations(&db).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v2_creates_new_tables() {
        let dir = std::env::temp_dir().join(format!("vhnas_test_v2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("t.redb");
        let db = Database::create(&db_path).unwrap();
        run_migrations(&db).unwrap();
        assert_eq!(
            read_meta_u32(&db, schema::KEY_SCHEMA_VERSION),
            Some(2),
            "schema_version 应推进到 2"
        );
        // 5 张新表均可读打开（不存在则 open_table 报错）
        {
            let txn = db.begin_read().unwrap();
            for t in [
                schema::PHOTO_DIRS,
                schema::BACKUP_TASKS,
            ] {
                txn.open_table(t).unwrap();
            }
            txn.open_table(schema::PHOTOS).unwrap();
            txn.open_table(schema::PHOTOS_TAKEN).unwrap();
            txn.open_table(schema::BACKUP_RUNS).unwrap();
        }
        // 幂等：重复迁移不报错、版本不变
        run_migrations(&db).unwrap();
        assert_eq!(
            read_meta_u32(&db, schema::KEY_SCHEMA_VERSION),
            Some(2)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v1_to_v2_upgrade_preserves_data() {
        // 模拟 v1 库：跑完 v0→v1 后写入一条旧数据，再手动升 v2，验证数据保留
        let dir = std::env::temp_dir().join(format!("vhnas_test_v1up_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("t.redb");
        let db = Database::create(&db_path).unwrap();
        migrate_v0_to_v1(&db).unwrap();
        {
            let txn = db.begin_write().unwrap();
            {
                let mut t = txn.open_table(schema::CONFIG).unwrap();
                t.insert("legacy", "{\"v\":1}").unwrap();
            }
            txn.commit().unwrap();
        }
        run_migrations(&db).unwrap();
        assert_eq!(read_meta_u32(&db, schema::KEY_SCHEMA_VERSION), Some(2));
        let txn = db.begin_read().unwrap();
        let t = txn.open_table(schema::CONFIG).unwrap();
        assert_eq!(t.get("legacy").unwrap().unwrap().value(), "{\"v\":1}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
