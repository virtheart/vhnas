//! 照片索引 redb 读写封装（架构 §1.3 index.rs）。
//!
//! 表布局（schema v2，V02 已建）：
//! - `PHOTO_DIRS`：str 键（dir_id）→ `PhotoDir` JSON
//! - `PHOTOS`：u64 键（photo_id，META photo_seq 自增）→ `PhotoRecord` JSON
//! - `PHOTOS_TAKEN`：(u64 taken_at, u64 photo_id) 复合键 → 恒空串；
//!   逆序 range scan 即时间线，不预聚合。
//!
//! 写事务统一经 `Db::with_write_txn`（内部串行化），读事务直接 begin_read。

use crate::db::{schema, Db};
use crate::error::{map_internal, CoreError};
use redb::{ReadableDatabase, ReadableTable, ReadableTableMetadata};
use std::sync::Arc;

pub use crate::db::schema::{PhotoDir, PhotoRecord};

/// 照片索引仓储。
pub struct PhotoIndex {
    db: Arc<Db>,
}

impl PhotoIndex {
    /// 构建仓储（共享 Db）。
    #[must_use]
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    // ---- PHOTO_DIRS ----

    /// 全部照片目录。
    ///
    /// # Errors
    /// DB 读失败时返回错误。
    pub fn list_dirs(&self) -> Result<Vec<PhotoDir>, CoreError> {
        let rows = self.db.iter_table(&schema::PHOTO_DIRS)?;
        let mut out = Vec::with_capacity(rows.len());
        for (_, v) in rows {
            match serde_json::from_str::<PhotoDir>(&v) {
                Ok(d) => out.push(d),
                Err(e) => {
                    tracing::warn!(target: "vhnas::photos", "PHOTO_DIRS 记录解析失败：{e}");
                }
            }
        }
        out.sort_by(|a, b| a.added_at.cmp(&b.added_at).then_with(|| a.id.cmp(&b.id)));
        Ok(out)
    }

    /// 按 id 取单个照片目录。
    ///
    /// # Errors
    /// DB 读失败时返回错误。
    pub fn get_dir(&self, dir_id: &str) -> Result<Option<PhotoDir>, CoreError> {
        self.db.get_json::<PhotoDir>(&schema::PHOTO_DIRS, dir_id)
    }

    /// 写入照片目录（新增与扫描状态更新共用）。
    ///
    /// # Errors
    /// DB 写失败时返回错误。
    pub fn put_dir(&self, dir: &PhotoDir) -> Result<(), CoreError> {
        self.db.put_json(&schema::PHOTO_DIRS, &dir.id, dir)
    }

    /// 删除照片目录。
    ///
    /// # Errors
    /// DB 写失败时返回错误。
    pub fn delete_dir(&self, dir_id: &str) -> Result<(), CoreError> {
        self.db.delete_key(&schema::PHOTO_DIRS, dir_id)
    }

    // ---- PHOTOS / PHOTOS_TAKEN ----

    /// 分配下一个 photo_id（META photo_seq 自增；max+1 兜底，同 recycle_seq 口径）。
    ///
    /// # Errors
    /// DB 读写失败时返回错误。
    pub fn next_photo_id(&self) -> Result<u64, CoreError> {
        self.db.with_write_txn(|txn| {
            let mut meta = map_internal(txn.open_table(schema::META))?;
            let seq = meta
                .get(schema::KEY_PHOTO_SEQ)
                .map_err(|e| CoreError::Internal(e.to_string()))?
                .map(|g| g.value().parse::<u64>().unwrap_or(0))
                .unwrap_or(0);
            // seq 里存的是"已分配的最大 id"，下一个 id = seq + 1
            let next = seq + 1;
            map_internal(meta.insert(schema::KEY_PHOTO_SEQ, next.to_string().as_str()))?;
            Ok(next)
        })
    }

    /// 写入照片主索引 + 时间线索引（同一写事务保证一致性）。
    ///
    /// # Errors
    /// DB 写失败时返回错误。
    pub fn put_photo(&self, photo: &PhotoRecord) -> Result<(), CoreError> {
        let raw = serde_json::to_string(photo)
            .map_err(|e| CoreError::Internal(format!("PhotoRecord 序列化失败：{e}")))?;
        self.db.with_write_txn(|txn| {
            {
                let mut photos = map_internal(txn.open_table(schema::PHOTOS))?;
                map_internal(photos.insert(photo.id, raw.as_str()))?;
            }
            {
                let mut taken = map_internal(txn.open_table(schema::PHOTOS_TAKEN))?;
                map_internal(taken.insert((photo.taken_at, photo.id), ""))?;
            }
            Ok(())
        })
    }

    /// 按 id 取单张照片。
    ///
    /// # Errors
    /// DB 读失败时返回错误。
    pub fn get_photo(&self, photo_id: u64) -> Result<Option<PhotoRecord>, CoreError> {
        self.db.get_json_u64::<PhotoRecord>(&schema::PHOTOS, photo_id)
    }

    /// 删除照片主索引 + 时间线索引（同一写事务）。
    ///
    /// # Errors
    /// DB 写失败时返回错误。
    pub fn delete_photo(&self, photo: &PhotoRecord) -> Result<(), CoreError> {
        self.db.with_write_txn(|txn| {
            {
                let mut photos = map_internal(txn.open_table(schema::PHOTOS))?;
                map_internal(photos.remove(photo.id))?;
            }
            {
                let mut taken = map_internal(txn.open_table(schema::PHOTOS_TAKEN))?;
                map_internal(taken.remove((photo.taken_at, photo.id)))?;
            }
            Ok(())
        })
    }

    /// 某目录下的全部照片（删除目录时级联清理用）。
    ///
    /// # Errors
    /// DB 读失败时返回错误。
    pub fn photos_of_dir(&self, dir_id: &str) -> Result<Vec<PhotoRecord>, CoreError> {
        let rows = self.db.iter_u64_table(&schema::PHOTOS)?;
        let mut out = Vec::new();
        for (_, v) in rows {
            match serde_json::from_str::<PhotoRecord>(&v) {
                Ok(p) if p.dir_id == dir_id => out.push(p),
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(target: "vhnas::photos", "PHOTOS 记录解析失败：{e}");
                }
            }
        }
        Ok(out)
    }

    /// 全库照片数（状态面板展示）。
    ///
    /// # Errors
    /// DB 读失败时返回错误。
    pub fn photo_count(&self) -> Result<u64, CoreError> {
        let read = self
            .db
            .raw()
            .begin_read()
            .map_err(|e| CoreError::Internal(e.to_string()))?;
        let table = read
            .open_table(schema::PHOTOS)
            .map_err(|e| CoreError::Internal(e.to_string()))?;
        let n = table
            .len()
            .map_err(|e| CoreError::Internal(e.to_string()))?;
        Ok(n)
    }

    /// 时间线游标分页：`(taken_at, photo_id)` 复合键逆序，`cursor` 为上一批
    /// 末条的复合键（None = 从最新开始），每批 `limit` 条。
    ///
    /// 不预聚合（架构 §1.3）：redb range scan 天然有序，单批仅物化 limit 行。
    ///
    /// # Errors
    /// DB 读失败时返回错误。
    pub fn timeline_page(
        &self,
        cursor: Option<(u64, u64)>,
        limit: usize,
    ) -> Result<Vec<PhotoRecord>, CoreError> {
        let read = self
            .db
            .raw()
            .begin_read()
            .map_err(|e| CoreError::Internal(e.to_string()))?;
        let table = read
            .open_table(schema::PHOTOS_TAKEN)
            .map_err(|e| CoreError::Internal(e.to_string()))?;

        // 逆序 range：cursor 为界（严格小于），None 则全表逆序。
        // 注意 redb 4.x 的 range 只收 1 个泛型参数（KR）。
        let iter: Vec<(u64, u64)> = match cursor {
            None => table
                .range::<(u64, u64)>(..)
                .map_err(|e| CoreError::Internal(e.to_string()))?
                .rev()
                .take(limit)
                .filter_map(|r| r.ok().map(|(k, _)| k.value()))
                .collect(),
            Some((ct, cid)) => table
                .range::<(u64, u64)>(..=(ct, cid))
                .map_err(|e| CoreError::Internal(e.to_string()))?
                .rev()
                .skip(1) // 跳过 cursor 本身
                .take(limit)
                .filter_map(|r| r.ok().map(|(k, _)| k.value()))
                .collect(),
        };
        drop(table);
        drop(read);

        iter.into_iter()
            .map(|(_, pid)| {
                self.get_photo(pid)?.ok_or_else(|| {
                    // 时间线索引存在但主索引缺失：索引不一致（不应发生），跳过由调用方处理
                    CoreError::Internal(format!("时间线索引指向缺失照片 id={pid}"))
                })
            })
            .collect()
    }

    /// 目录视图分页：某目录内按 taken_at 逆序（内存过滤后排序，目录级数据量有限）。
    ///
    /// # Errors
    /// DB 读失败时返回错误。
    pub fn folder_page(
        &self,
        dir_id: &str,
        cursor: Option<(u64, u64)>,
        limit: usize,
    ) -> Result<Vec<PhotoRecord>, CoreError> {
        let mut all = self.photos_of_dir(dir_id)?;
        // 时间线口径一致：taken_at 逆序，id 逆序为次序
        all.sort_by(|a, b| b.taken_at.cmp(&a.taken_at).then_with(|| b.id.cmp(&a.id)));
        let start = match cursor {
            None => 0,
            Some((ct, cid)) => all
                .iter()
                .position(|p| p.taken_at < ct || (p.taken_at == ct && p.id < cid))
                .unwrap_or(all.len()),
        };
        Ok(all.into_iter().skip(start).take(limit).collect())
    }
}
