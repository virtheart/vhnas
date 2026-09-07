//! 照片扫描器（架构 §1.3 scanner.rs）。
//!
//! 触发：模块启用时全量扫（千张 ≤5 分钟口径）+ 每 10 分钟增量
//! （mtime+size 比对，变更才重读 EXIF）；目录删除 → 级联删索引行。
//!
//! 流程约束（红线）：
//! - 手写递归 read_dir，跳过隐藏目录（`.` 前缀），不引入 walkdir；
//! - 扩展名过滤 jpg/jpeg/png/heic/heif；**heic 只索引不缩略**（macOS
//!   系统解码不可用，`heic:true` 标注，缩略图代理按此拒绝）；
//! - `kamadak-exif` 读拍摄时间/相机/朝向/GPS；
//! - `image` 只读头部取宽高（`ImageReader::into_dimensions()`，不解码全图）；
//! - 单文件处理完即释放，无批量驻留；
//! - 无 EXIF 回落文件 mtime，`has_exif:false`；
//! - 全部阻塞 IO 在 `spawn_blocking` 内执行（不阻塞 2-worker runtime）。

use crate::db::schema::{PhotoDir, PhotoRecord};
use crate::error::CoreError;
use crate::photos::index::PhotoIndex;
use crate::util::conn_registry::now_secs;
use image::ImageReader;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::Mutex;

/// 支持的扩展名（小写比较）。
const EXTS: [&str; 5] = ["jpg", "jpeg", "png", "heic", "heif"];

/// 增量扫描周期（架构 §1.3：每 10 分钟）。
pub const INCREMENTAL_INTERVAL_SECS: u64 = 600;

/// 扫描器：持有索引句柄与取消标记。
pub struct PhotoScanner {
    index: Arc<PhotoIndex>,
    /// 取消标记（模块 shutdown 置位，扫描循环协作退出）
    cancelled: Arc<AtomicBool>,
    /// 上一轮增量任务句柄（shutdown abort 用）
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl PhotoScanner {
    /// 取消标记只读访问。
    #[must_use]
    pub fn cancelled(&self) -> &AtomicBool {
        &self.cancelled
    }

    /// 同步取消请求（协作标记，不等待任务退出）。
    pub fn request_cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// 单文件 EXIF 解析结果（含尺寸与元数据；GPS 为 DMS → 十进制度）。
#[derive(Debug, Default, Clone)]
struct ParsedMeta {
    taken_at: Option<u64>,
    camera: Option<String>,
    orientation: Option<u16>,
    gps: Option<(f64, f64)>,
    width: u32,
    height: u32,
}

impl PhotoScanner {
    /// 构建扫描器。
    #[must_use]
    pub fn new(index: Arc<PhotoIndex>) -> Self {
        Self {
            index,
            cancelled: Arc::new(AtomicBool::new(false)),
            task: Mutex::new(None),
        }
    }

    /// EXIF 容器能否成功解析（has_exif 精确判定用）。
    fn exif_container_ok(path: &Path) -> bool {
        std::fs::File::open(path).is_ok_and(|f| {
            exif::Reader::new()
                .read_from_container(&mut BufReader::new(f))
                .is_ok()
        })
    }

    /// 生成单文件元数据（`abs` 必须存在；阻塞调用，须在 spawn_blocking 内）。
    fn parse_file(path: &Path, mtime: u64) -> ParsedMeta {
        let mut meta = ParsedMeta::default();

        // 1) EXIF（读失败静默回落 mtime：损坏/不支持容器的文件不算扫描错误）
        if let Ok(file) = std::fs::File::open(path) {
            if let Ok(exif) = exif::Reader::new().read_from_container(&mut BufReader::new(&file)) {
                meta.taken_at = exif
                    .get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY)
                    .or_else(|| exif.get_field(exif::Tag::DateTime, exif::In::PRIMARY))
                    .and_then(|f| match &f.value {
                        exif::Value::Ascii(v) => v.first().map(|raw| raw.as_slice()),
                        _ => None,
                    })
                    .and_then(|raw| exif::DateTime::from_ascii(raw).ok())
                    .and_then(|dt| datetime_to_unix(&dt));
                meta.camera = camera_string(
                    exif.get_field(exif::Tag::Make, exif::In::PRIMARY),
                    exif.get_field(exif::Tag::Model, exif::In::PRIMARY),
                );
                meta.orientation = exif
                    .get_field(exif::Tag::Orientation, exif::In::PRIMARY)
                    .and_then(|f| f.value.get_uint(0))
                    .filter(|v| (1..=8).contains(v))
                    .map(|v| v as u16);
                meta.gps = parse_gps(
                    exif.get_field(exif::Tag::GPSLatitude, exif::In::PRIMARY),
                    exif.get_field(exif::Tag::GPSLatitudeRef, exif::In::PRIMARY),
                    exif.get_field(exif::Tag::GPSLongitude, exif::In::PRIMARY),
                    exif.get_field(exif::Tag::GPSLongitudeRef, exif::In::PRIMARY),
                );
            }
        }

        // 2) 头部宽高（into_dimensions 仅读头部，不解码像素；失败记 0 表示未知）
        if let Ok(f2) = std::fs::File::open(path) {
            if let Ok(reader) = ImageReader::new(BufReader::new(f2)).with_guessed_format() {
                if let Ok(dims) = reader.into_dimensions() {
                    meta.width = dims.0;
                    meta.height = dims.1;
                }
            }
        }

        // 3) 无 EXIF 回落 mtime（架构 §1.3）
        if meta.taken_at.is_none() {
            meta.taken_at = Some(mtime);
        }
        meta
    }

    /// 扫描单个目录：全量（sync_changed=false 时跳过 mtime+size 一致的文件）。
    ///
    /// 返回本次扫描落库的照片总数。目录不可达时写 scan_state=error。
    ///
    /// # Errors
    /// 仅在 DB 写失败时返回错误（单文件 IO 失败跳过不中断）。
    pub fn scan_dir_blocking(&self, dir: &PhotoDir, incremental: bool) -> Result<u64, CoreError> {
        let root = PathBuf::from(&dir.path);
        if !root.is_dir() {
            // 目录不可达 → 状态落库（5001 语义留给 API 层即时校验；扫描侧标记）
            let mut bad = dir.clone();
            bad.scan_state = "error".to_string();
            bad.last_scan_at = now_secs();
            self.index.put_dir(&bad)?;
            return Ok(0);
        }

        // 现有索引：rel_path → (mtime, size, photo_id, taken_at)（增量比对基线）
        let existing: std::collections::HashMap<String, (u64, u64, u64, u64)> = self
            .index
            .photos_of_dir(&dir.id)?
            .into_iter()
            .map(|p| (p.rel_path.clone(), (p.mtime, p.size, p.id, p.taken_at)))
            .collect();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

        // 递归遍历（手写栈，跳隐藏目录）
        let mut count: u64 = 0;
        let mut stack: Vec<PathBuf> = vec![root.clone()];
        while let Some(cur) = stack.pop() {
            if self.cancelled.load(Ordering::Relaxed) {
                return Ok(count);
            }
            let entries = match std::fs::read_dir(&cur) {
                Ok(it) => it,
                Err(e) => {
                    tracing::warn!(target: "vhnas::photos", dir = %dir.label, "read_dir 失败：{e}");
                    continue;
                }
            };
            for entry in entries.flatten() {
                let p = entry.path();
                let Ok(ft) = entry.file_type() else { continue };
                if ft.is_dir() {
                    // 跳过隐藏目录（.  开头，含 .Photos/ .Trashes 等系统目录）
                    if p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with('.'))
                    {
                        continue;
                    }
                    stack.push(p);
                } else if ft.is_file() {
                    let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    if !is_photo_ext(name) {
                        continue;
                    }
                    let Ok(md) = p.metadata() else { continue };
                    let rel = match p.strip_prefix(&root) {
                        Ok(r) => r.to_string_lossy().replace('\\', "/"),
                        Err(_) => continue,
                    };
                    seen.insert(rel.clone());
                    let mtime = md
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let size = md.len();

                    // 增量：mtime+size 未变 → 跳过（不重读 EXIF）
                    if incremental
                        && existing
                            .get(&rel)
                            .is_some_and(|&(em, es, _, _)| em == mtime && es == size)
                    {
                        continue;
                    }

                    // 单文件处理：解析 EXIF/尺寸 → 落库 → 立即释放
                    let meta = Self::parse_file(&p, mtime);
                    let taken_at = meta.taken_at.unwrap_or(mtime);
                    // 时间线索引键变化（taken_at 变了）→ 先删旧复合键再写新
                    if let Some(&(_, _, pid, old_taken)) = existing.get(&rel) {
                        if old_taken != taken_at {
                            if let Ok(Some(old)) = self.index.get_photo(pid) {
                                let _ = self.index.delete_photo(&old);
                            }
                        }
                    }
                    // has_exif 判定：任一 EXIF 字段解析成功即 true；全无特征时
                    // （taken_at 回落 mtime 的候选）重开容器验证一次。
                    let has_exif = meta.camera.is_some()
                        || meta.orientation.is_some()
                        || meta.gps.is_some()
                        || Self::exif_container_ok(&p);
                    let photo = PhotoRecord {
                        id: match existing.get(&rel) {
                            // 已有记录复用 id（mtime/size 或 taken_at 变更场景）
                            Some(&(_, _, pid, _)) => pid,
                            None => self.index.next_photo_id()?,
                        },
                        dir_id: dir.id.clone(),
                        rel_path: rel,
                        file_name: name.to_string(),
                        size,
                        mtime,
                        taken_at,
                        has_exif,
                        camera: meta.camera,
                        width: meta.width,
                        height: meta.height,
                        orientation: meta.orientation,
                        gps: meta.gps,
                        heic: is_heic(name),
                    };
                    self.index.put_photo(&photo)?;
                    count += 1;
                }
            }
        }

        // 文件被删除 → 级联删索引行
        for (rel, (_, _, pid, taken_at)) in existing {
            if !seen.contains(&rel) {
                if let Ok(Some(old)) = self.index.get_photo(pid) {
                    let _ = self.index.delete_photo(&old);
                } else {
                    // 主索引缺失时直接删时间线复合键（保持索引一致）
                    let _ = self.index.delete_photo(&PhotoRecord {
                        id: pid,
                        taken_at,
                        ..dummy_record()
                    });
                }
            }
        }

        // 目录扫描状态落库
        let mut done = dir.clone();
        done.scan_state = "done".to_string();
        done.last_scan_at = now_secs();
        done.file_count = self.index.photos_of_dir(&dir.id)?.len() as u64;
        self.index.put_dir(&done)?;
        Ok(count)
    }

    /// 启动后台扫描循环：立即全量 → 每 10 分钟增量，直到 shutdown。
    /// 由模块（bin 层 tokio 上下文内）调用；返回循环任务句柄。
    pub async fn spawn_loop(self: &Arc<Self>, dirs: Vec<PhotoDir>) -> tokio::task::JoinHandle<()> {
        let this = Arc::clone(self);
        tokio::spawn(async move {
            // 首轮：全量（逐目录）
            for dir in &dirs {
                if this.cancelled.load(Ordering::Relaxed) {
                    return;
                }
                let scanner = Arc::clone(&this);
                let d = dir.clone();
                // 扫描主体在 spawn_blocking，避免阻塞 2-worker runtime
                let res = tokio::task::spawn_blocking(move || {
                    scanner.scan_dir_blocking(&d, false)
                })
                .await;
                match res {
                    Ok(Ok(n)) => {
                        tracing::info!(target: "vhnas::photos", dir = %dir.label, "全量扫描完成：{n} 个文件入库");
                    }
                    Ok(Err(e)) => {
                        tracing::warn!(target: "vhnas::photos", dir = %dir.label, "全量扫描失败：{e}");
                    }
                    Err(e) => {
                        tracing::warn!(target: "vhnas::photos", dir = %dir.label, "扫描任务崩溃：{e}");
                    }
                }
            }
            // 增量循环
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(
                INCREMENTAL_INTERVAL_SECS,
            ));
            tick.tick().await; // interval 首个 tick 立即返回，跳过
            loop {
                if this.cancelled.load(Ordering::Relaxed) {
                    return;
                }
                tick.tick().await;
                if this.cancelled.load(Ordering::Relaxed) {
                    return;
                }
                let Ok(dirs_now) = this.index.list_dirs() else {
                    continue;
                };
                for dir in dirs_now {
                    if this.cancelled.load(Ordering::Relaxed) {
                        return;
                    }
                    if dir.scan_state == "error" {
                        // 上一轮 error 的目录仍尝试恢复扫描（可能临时掉线已恢复）
                        tracing::info!(target: "vhnas::photos", dir = %dir.label, "增量扫描重试 error 目录");
                    }
                    let scanner = Arc::clone(&this);
                    let label = dir.label.clone();
                    let res = tokio::task::spawn_blocking(move || {
                        scanner.scan_dir_blocking(&dir, true)
                    })
                    .await;
                    if let Ok(Err(e)) = res {
                        tracing::warn!(target: "vhnas::photos", dir = %label, "增量扫描失败：{e}");
                    }
                }
            }
        })
    }

    /// 优雅停机：置取消标记 + abort 任务。
    pub async fn shutdown(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(h) = self.task.lock().await.take() {
            h.abort();
        }
    }
}

/// 扩展名是否为照片类型。
#[must_use]
pub fn is_photo_ext(name: &str) -> bool {
    let lower = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    name.rsplit('.').count() > 1 && EXTS.contains(&lower.as_str())
}

/// 是否 HEIC/HEIF（只索引不缩略）。
#[must_use]
pub fn is_heic(name: &str) -> bool {
    let lower = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    lower == "heic" || lower == "heif"
}

/// EXIF DateTime（无时区信息）→ Unix 秒。按 UTC 解释（口径：NAS 本地化管理，
/// 时间线排序不受影响——同一文件系内一致）。
#[must_use]
pub fn datetime_to_unix(dt: &exif::DateTime) -> Option<u64> {
    // 天文算法简化：days from civil epoch（Howard Hinnant 公式）
    let y = i64::from(dt.year);
    let m = i64::from(dt.month);
    let d = i64::from(dt.day);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let yy = if m <= 2 { y - 1 } else { y };
    let era = if yy >= 0 { yy } else { yy - 399 } / 400;
    let yoe = yy - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400
        + i64::from(dt.hour) * 3_600
        + i64::from(dt.minute) * 60
        + i64::from(dt.second);
    // offset 为分钟（若 EXIF 带时区偏移）
    let offset = i64::from(dt.offset.unwrap_or(0)) * 60;
    u64::try_from(secs - offset).ok()
}

/// Make/Model 拼接（"Make Model"；缺一则取另一）。
fn camera_string(
    make: Option<&exif::Field>,
    model: Option<&exif::Field>,
) -> Option<String> {
    fn ascii_of(f: &exif::Field) -> Option<String> {
        match &f.value {
            exif::Value::Ascii(v) => v
                .first()
                .map(|raw| String::from_utf8_lossy(raw).trim().to_string())
                .filter(|s| !s.is_empty()),
            _ => None,
        }
    }
    let m = make.and_then(ascii_of);
    let d = model.and_then(ascii_of);
    match (m, d) {
        (Some(a), Some(b)) => Some(format!("{a} {b}")),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// GPS DMS → 十进制度（N/E 为正，S/W 为负）。
#[allow(clippy::needless_pass_by_value)]
fn parse_gps(
    lat: Option<&exif::Field>,
    lat_ref: Option<&exif::Field>,
    lon: Option<&exif::Field>,
    lon_ref: Option<&exif::Field>,
) -> Option<(f64, f64)> {
    fn dms(f: &exif::Field) -> Option<f64> {
        match &f.value {
            exif::Value::Rational(v) if v.len() >= 3 => {
                let deg = v[0].to_f64();
                let min = v[1].to_f64();
                let sec = v[2].to_f64();
                // 0/0 分母（损坏数据）防御
                if !deg.is_finite() || !min.is_finite() || !sec.is_finite() {
                    return None;
                }
                Some(deg + min / 60.0 + sec / 3600.0)
            }
            _ => None,
        }
    }
    fn ref_sign(f: Option<&exif::Field>) -> f64 {
        f.and_then(|field| match &field.value {
            exif::Value::Ascii(v) => v.first().map(|raw| raw.first().copied().unwrap_or(b'N')),
            _ => None,
        })
        .map(|c| if c == b'S' || c == b'W' { -1.0 } else { 1.0 })
        .unwrap_or(1.0)
    }
    let lat_v = lat.and_then(dms)? * ref_sign(lat_ref);
    let lon_v = lon.and_then(dms)? * ref_sign(lon_ref);
    Some((lat_v, lon_v))
}

/// 删除时间线残留键用的最小占位记录。
fn dummy_record() -> PhotoRecord {
    PhotoRecord {
        id: 0,
        dir_id: String::new(),
        rel_path: String::new(),
        file_name: String::new(),
        size: 0,
        mtime: 0,
        taken_at: 0,
        has_exif: false,
        camera: None,
        width: 0,
        height: 0,
        orientation: None,
        gps: None,
        heic: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ext_filter() {
        assert!(is_photo_ext("a.jpg"));
        assert!(is_photo_ext("A.JPEG"));
        assert!(is_photo_ext("img.heic"));
        assert!(is_photo_ext("photo.png"));
        assert!(!is_photo_ext("noext"));
        assert!(!is_photo_ext("movie.mp4"));
        // 注：.hidden.jpg 会被 is_photo_ext 认可（有合法扩展名），但扫描器
        // 在「目录级」排除隐藏目录（.hidden/ 整个跳过），文件级不需重复处理
        assert!(!is_photo_ext("a.tar.jpg.bak"));
    }

    #[test]
    fn heic_flag() {
        assert!(is_heic("x.heic"));
        assert!(is_heic("x.HEIF"));
        assert!(!is_heic("x.jpg"));
    }

    #[test]
    fn datetime_conversion() {
        // 2026-03-15 10:30:00 UTC = 1773570600
        let dt = exif::DateTime::from_ascii(b"2026:03:15 10:30:00").unwrap();
        assert_eq!(datetime_to_unix(&dt), Some(1_773_570_600));
        // 非法月份 → None
        let bad = exif::DateTime::from_ascii(b"2026:13:15 10:30:00").unwrap();
        assert_eq!(datetime_to_unix(&bad), None);
    }

    #[test]
    fn datetime_with_offset() {
        // +08:00 → UTC 减 8h
        let mut dt = exif::DateTime::from_ascii(b"2026:03:15 18:30:00").unwrap();
        dt.offset = Some(480);
        assert_eq!(datetime_to_unix(&dt), Some(1_773_570_600));
    }
}
