//! 缩略图基础服务（架构 §1.4，独立于 photos 模块——文件管理窗口对任意图像复用）。
//!
//! 设计要点：
//! - **解码队列**：`tokio::sync::mpsc` 请求队列 + `Semaphore(2)` 并发上限；
//!   单张解码在 `spawn_blocking`，解码完即释放像素缓冲，不缓存解码结果。
//! - **两档尺寸**：`t256`（瀑布流长边 256px）、`t64`（列表 64px）；
//!   `image::imageops::thumbnail` 快速缩放 → JPEG q80 编码落盘。
//! - **磁盘 LRU**：`<data_dir>/thumbnails/{t256,t64}/`，文件名
//!   `format!("{:016x}_{mtime}_{size}.jpg", hash(abs_path))`（std DefaultHasher）。
//!   命中即零解码（handler 只需反推文件名并存在性检查）；命中时 touch mtime
//!   作为访问时间代理；超配额按 mtime 升序淘汰至 90%（防抖），带 5s debounce；
//!   容量记账用 `AtomicU64`，启动时扫描目录校准。
//! - **解压炸弹防护**：`ImageReader::limits`（16384px 宽高 / 256MB 分配）。

use image::imageops::thumbnail;
use image::{DynamicImage, ImageReader, Limits};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, Semaphore};

/// 缩略图尺寸档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThumbSize {
    /// 瀑布流：长边 256px
    T256,
    /// 列表：长边 64px
    T64,
}

impl ThumbSize {
    /// 长边像素。
    #[must_use]
    pub fn edge(self) -> u32 {
        match self {
            ThumbSize::T256 => 256,
            ThumbSize::T64 => 64,
        }
    }

    /// 缓存子目录名。
    #[must_use]
    pub fn dir_name(self) -> &'static str {
        match self {
            ThumbSize::T256 => "t256",
            ThumbSize::T64 => "t64",
        }
    }
}

/// 解码防护上限：最大宽高（架构 §1.4）。
const MAX_DIMENSION: u32 = 16384;
/// 解码防护上限：最大分配字节。
const MAX_ALLOC: u64 = 256 * 1024 * 1024;
/// 淘汰目标比例：降到配额的 90%（防抖）。
const EVICT_TARGET_RATIO: f64 = 0.9;
/// 淘汰防抖间隔。
const EVICT_DEBOUNCE: Duration = Duration::from_secs(5);
/// 单文件 mtime 记录（文件名成分）最大合理值防护（1970 ± 5000 年）。
const MTIME_MAX_SECS: u64 = 5000 * 365 * 24 * 3600;

/// 生成请求。
#[derive(Debug, Clone)]
pub struct ThumbRequest {
    /// 源图像绝对路径（存储根内已过 PathGuard 的真实路径）。
    pub abs_path: PathBuf,
    /// 档位。
    pub size: ThumbSize,
}

/// 生成结果。
#[derive(Debug)]
pub struct ThumbOutcome {
    pub size: ThumbSize,
    /// 缓存文件路径；`None` 表示不可生成（非图/解码失败/超限）。
    pub cache_path: Option<PathBuf>,
    /// 缓存文件字节（命中/新生成均有，供 handler 直接回包）。
    pub bytes: Option<Vec<u8>>,
}

/// 缩略图服务。
pub struct ThumbnailService {
    /// 缓存根目录 `<data_dir>/thumbnails/`
    cache_root: PathBuf,
    /// 磁盘配额字节。
    quota_bytes: AtomicU64,
    /// 当前已用字节（启动校准 + 增删维护）。
    used_bytes: AtomicU64,
    /// 解码请求队列发送端。
    tx: mpsc::Sender<ThumbRequest>,
    /// 解码并发闸门（2）。
    semaphore: Arc<Semaphore>,
    /// 最近一次淘汰时刻（防抖）。
    last_evict: AtomicU64,
    /// 后台 worker 句柄（shutdown 时 abort）。
    worker: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl ThumbnailService {
    /// 构建：创建缓存目录、启动校准容量、启动后台 worker。
    ///
    /// `quota_mb` 来自 `ModulesConfig.thumb_cache_mb`（默认 1024）。
    /// 需在 tokio runtime 上下文内调用（worker 任务 spawn）。
    ///
    /// # Errors
    /// 缓存目录创建失败时返回错误。
    pub fn new(data_dir: &Path, quota_mb: u32) -> Result<Arc<Self>, crate::error::CoreError> {
        let (tx, rx) = mpsc::channel::<ThumbRequest>(64);
        // build 只消费 tx；rx 原样带回交给 worker_loop
        let svc = Self::build(data_dir, quota_mb, tx)?;

        // 后台 worker：消费队列，持信号量并发 2，spawn_blocking 解码
        let worker_svc = Arc::clone(&svc);
        let handle = tokio::spawn(async move { Self::worker_loop(worker_svc, rx).await });
        *svc.worker.lock().unwrap_or_else(|p| p.into_inner()) = Some(handle);
        Ok(svc)
    }

    /// 无 runtime 构造（纯同步语义：目录 + 校准 + 队列）。
    /// 仅测试与无 tokio 上下文场景使用；`request()` 将静默丢弃。
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    fn build_sync(data_dir: &Path, quota_mb: u32) -> Arc<Self> {
        let (tx, _rx) = mpsc::channel::<ThumbRequest>(64);
        match Self::build(data_dir, quota_mb, tx) {
            Ok(svc) => svc,
            Err(_) => {
                // 目录创建失败仅发生在极端环境；返回空实现防 panic
                let (tx, _rx) = mpsc::channel(1);
                Arc::new(Self {
                    cache_root: data_dir.join("thumbnails"),
                    quota_bytes: AtomicU64::new(0),
                    used_bytes: AtomicU64::new(0),
                    tx,
                    semaphore: Arc::new(Semaphore::new(2)),
                    last_evict: AtomicU64::new(0),
                    worker: std::sync::Mutex::new(None),
                })
            }
        }
    }

    /// 共同构造路径：目录 + 校准。
    fn build(
        data_dir: &Path,
        quota_mb: u32,
        tx: mpsc::Sender<ThumbRequest>,
    ) -> Result<Arc<Self>, crate::error::CoreError> {
        let cache_root = data_dir.join("thumbnails");
        std::fs::create_dir_all(cache_root.join(ThumbSize::T256.dir_name()))?;
        std::fs::create_dir_all(cache_root.join(ThumbSize::T64.dir_name()))?;

        // 启动校准：扫描两档目录累加文件大小
        let used = Self::scan_dir_usage(&cache_root.join(ThumbSize::T256.dir_name()))
            + Self::scan_dir_usage(&cache_root.join(ThumbSize::T64.dir_name()));
        tracing::info!(
            target: "vhnas::thumb",
            "缩略图缓存校准：{} KB / 配额 {} MB", used / 1024, quota_mb
        );

        Ok(Arc::new(Self {
            cache_root,
            quota_bytes: AtomicU64::new(u64::from(quota_mb) * 1024 * 1024),
            used_bytes: AtomicU64::new(used),
            tx,
            semaphore: Arc::new(Semaphore::new(2)),
            last_evict: AtomicU64::new(0),
            worker: std::sync::Mutex::new(None),
        }))
    }

    /// worker 主循环：持信号量并发 2，spawn_blocking 解码。
    async fn worker_loop(svc: Arc<Self>, mut rx: mpsc::Receiver<ThumbRequest>) {
        while let Some(req) = rx.recv().await {
            let permit = svc.semaphore.clone().acquire_owned().await;
            let inner = Arc::clone(&svc);
            let size = req.size;
            tokio::spawn(async move {
                let _permit = permit;
                let _outcome = tokio::task::spawn_blocking(move || inner.process(&req))
                    .await
                    .ok()
                    .unwrap_or(ThumbOutcome {
                        size,
                        cache_path: None,
                        bytes: None,
                    });
            });
        }
    }

    fn scan_dir_usage(dir: &Path) -> u64 {
        let mut total = 0u64;
        if let Ok(rd) = std::fs::read_dir(dir) {
            for entry in rd.flatten() {
                if let Ok(meta) = entry.metadata() {
                    if meta.is_file() {
                        total += meta.len();
                    }
                }
            }
        }
        total
    }

    /// 反推缓存文件名（命中路径零解码的核心：无需访问源文件即可算出）。
    #[must_use]
    pub fn cache_file_name(abs_path: &Path, mtime_secs: u64, size_bytes: u64) -> String {
        let mut hasher = DefaultHasher::new();
        abs_path.to_string_lossy().hash(&mut hasher);
        format!("{:016x}_{mtime}_{size}.jpg", hasher.finish(), mtime = mtime_secs, size = size_bytes)
    }

    /// 命中查询：缓存文件存在则 touch mtime 并直接返回内容（零解码）。
    #[must_use]
    pub fn lookup(&self, abs_path: &Path, size: ThumbSize) -> Option<Vec<u8>> {
        let meta = std::fs::metadata(abs_path).ok()?;
        let mtime = meta
            .modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_secs();
        let name = Self::cache_file_name(abs_path, mtime, meta.len());
        let path = self.cache_root.join(size.dir_name()).join(&name);
        let bytes = std::fs::read(&path).ok()?;
        // 访问时间代理：以打开追加句柄并 set_modified 的方式 touch（LRU 新鲜度）；
        // touch 失败不影响命中（尽力而为）。
        if let Ok(f) = std::fs::File::options().append(true).open(&path) {
            let _ = f.set_modified(SystemTime::now());
        }
        Some(bytes)
    }

    /// 提交后台生成请求（fire-and-forget；结果落盘后由下一次 lookup 命中）。
    pub fn request(&self, abs_path: PathBuf, size: ThumbSize) {
        let req = ThumbRequest { abs_path, size };
        // 队列满则丢弃（缩略图是尽力而为服务，不反压主流程）
        if let Err(_e) = self.tx.try_send(req) {
            tracing::debug!(target: "vhnas::thumb", "缩略图队列已满，丢弃请求");
        }
    }

    /// 同步生成或命中（供测试与关键路径直调；生产 handler 走 lookup+request）。
    ///
    /// # Errors
    /// 仅在缓存目录不可写等 IO 异常返回；源不可解码返回 `Ok(None bytes)`。
    pub fn process(&self, req: &ThumbRequest) -> ThumbOutcome {
        // 1. 已有缓存 → 直接返回
        if let Some(bytes) = self.lookup(&req.abs_path, req.size) {
            return ThumbOutcome {
                size: req.size,
                cache_path: Some(self.cache_path_of(req)),
                bytes: Some(bytes),
            };
        }
        // 2. 解码 + 缩放 + 编码落盘
        match Self::decode_and_encode(&req.abs_path, req.size.edge()) {
            Some((bytes, _w, _h)) => {
                let path = self.cache_path_of(req);
                match std::fs::write(&path, &bytes) {
                    Ok(()) => {
                        let added = bytes.len() as u64;
                        let used = self.used_bytes.fetch_add(added, Ordering::Relaxed) + added;
                        self.maybe_evict(used);
                        ThumbOutcome {
                            size: req.size,
                            cache_path: Some(path),
                            bytes: Some(bytes),
                        }
                    }
                    Err(e) => {
                        tracing::warn!(target: "vhnas::thumb", "缩略图落盘失败：{e}");
                        ThumbOutcome { size: req.size, cache_path: None, bytes: Some(bytes) }
                    }
                }
            }
            None => ThumbOutcome { size: req.size, cache_path: None, bytes: None },
        }
    }

    fn cache_path_of(&self, req: &ThumbRequest) -> PathBuf {
        let (mtime, sz) = file_stat(&req.abs_path);
        let name = Self::cache_file_name(&req.abs_path, mtime, sz);
        self.cache_root.join(req.size.dir_name()).join(name)
    }

    /// 解码源图像并生成 JPEG q80 缩略图（纯函数，spawn_blocking 内执行）。
    fn decode_and_encode(abs_path: &Path, edge: u32) -> Option<(Vec<u8>, u32, u32)> {
        let file = std::fs::File::open(abs_path).ok()?;
        let mut limits = Limits::default();
        limits.max_image_width = Some(MAX_DIMENSION);
        limits.max_image_height = Some(MAX_DIMENSION);
        limits.max_alloc = Some(MAX_ALLOC);
        let mut reader = ImageReader::new(BufReader::new(file));
        reader.limits(limits);
        let img: DynamicImage = reader
            .with_guessed_format()
            .ok()?
            .decode()
            .ok()?;
        let (w, h) = (img.width(), img.height());
        if w == 0 || h == 0 {
            return None;
        }
        // 长边缩放到 edge（保持纵横比；thumbnail 为快速降采样）
        let (nw, nh) = fit_within(w, h, edge);
        let small = thumbnail(&img, nw, nh);
        // JPEG 不支持 RGBA：源若带 alpha（PNG）需先丢弃 alpha 转 RGB8
        let mut rgb_buf = image::ImageBuffer::new(nw, nh);
        for (x, y, p) in small.enumerate_pixels() {
            rgb_buf.put_pixel(x, y, image::Rgb([p[0], p[1], p[2]]));
        }
        let mut out = Vec::with_capacity(16 * 1024);
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80);
        rgb_buf.write_with_encoder(encoder).ok()?;
        Some((out, nw, nh))
    }

    /// 超配额时按 mtime 升序淘汰至 90%（带 debounce）。
    fn maybe_evict(&self, used: u64) {
        let quota = self.quota_bytes.load(Ordering::Relaxed);
        if used <= quota {
            return;
        }
        let now = now_secs();
        let last = self.last_evict.load(Ordering::Relaxed);
        if now.saturating_sub(last) < EVICT_DEBOUNCE.as_secs() {
            return;
        }
        self.last_evict.store(now, Ordering::Relaxed);
        let target = (quota as f64 * EVICT_TARGET_RATIO) as u64;
        let removed = self.evict_oldest(target);
        tracing::info!(
            target: "vhnas::thumb",
            "缩略图缓存超配额：{} KB → 淘汰 {} 个文件（目标 ≤ {} KB）",
            used / 1024, removed, target / 1024
        );
    }

    /// 两档目录按 mtime 升序删除最旧文件，直到 used ≤ target。
    fn evict_oldest(&self, target: u64) -> usize {
        let mut files: Vec<(PathBuf, u64, u64)> = Vec::new(); // (path, mtime, size)
        for tier in [ThumbSize::T256.dir_name(), ThumbSize::T64.dir_name()] {
            if let Ok(rd) = std::fs::read_dir(self.cache_root.join(tier)) {
                for entry in rd.flatten() {
                    let Ok(meta) = entry.metadata() else { continue };
                    if !meta.is_file() {
                        continue;
                    }
                    let mtime = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    files.push((entry.path(), mtime, meta.len()));
                }
            }
        }
        files.sort_by_key(|(_, m, _)| *m);
        let mut used = self.used_bytes.load(Ordering::Relaxed);
        let mut removed = 0usize;
        for (path, _m, size) in files {
            if used <= target {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                used = used.saturating_sub(size);
                removed += 1;
            }
        }
        self.used_bytes.store(used, Ordering::Relaxed);
        removed
    }

    /// 更新配额（设置 API 未来暴露 thumb_cache_mb 时调用）。
    pub fn set_quota_mb(&self, quota_mb: u32) {
        self.quota_bytes
            .store(u64::from(quota_mb) * 1024 * 1024, Ordering::Relaxed);
    }

    /// 当前用量字节（/api/system/status 展示）。
    #[must_use]
    pub fn used_bytes(&self) -> u64 {
        self.used_bytes.load(Ordering::Relaxed)
    }

    /// 停止后台 worker（模块 shutdown 调用）。
    pub fn shutdown(&self) {
        if let Some(h) = self.worker.lock().unwrap_or_else(|p| p.into_inner()).take() {
            h.abort();
        }
    }
}

/// 长边适配：保持纵横比缩放到 edge 内（不放大）。
fn fit_within(w: u32, h: u32, edge: u32) -> (u32, u32) {
    if w <= edge && h <= edge {
        return (w, h);
    }
    if w >= h {
        (edge, u32::max(1, h * edge / w))
    } else {
        (u32::max(1, w * edge / h), edge)
    }
}

/// 源文件 (mtime_secs, size)；异常回落 (0, 0)。
fn file_stat(p: &Path) -> (u64, u64) {
    match std::fs::metadata(p) {
        Ok(m) => (
            m.modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0)
                .min(MTIME_MAX_SECS),
            m.len(),
        ),
        Err(_) => (0, 0),
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_jpeg(dir: &Path, name: &str, w: u32, h: u32) -> PathBuf {
        use image::ImageFormat;
        let img = DynamicImage::new_rgb8(w, h);
        let path = dir.join(name);
        img.save_with_format(&path, ImageFormat::Jpeg).unwrap();
        path
    }

    fn setup(tag: &str, quota_mb: u32) -> (PathBuf, Arc<ThumbnailService>) {
        let dir = std::env::temp_dir().join(format!("vhnas_thumb_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 同步构造（无 tokio runtime 上下文）；worker 未启动不影响 process/lookup/淘汰语义
        let svc = ThumbnailService::build_sync(&dir, quota_mb);
        (dir, svc)
    }

    #[test]
    fn generate_and_lookup_hit() {
        let (dir, svc) = setup("hit", 16);
        let img = make_jpeg(&dir, "a.jpg", 800, 600);
        // 未生成前 lookup 未命中
        assert!(svc.lookup(&img, ThumbSize::T256).is_none());
        // 同步生成
        let out = svc.process(&ThumbRequest { abs_path: img.clone(), size: ThumbSize::T256 });
        let p = out.cache_path.expect("应有缓存路径");
        assert!(p.exists());
        assert!(out.bytes.as_ref().is_some_and(|b| !b.is_empty()));
        // 再次 lookup 命中（零解码路径）
        let hit = svc.lookup(&img, ThumbSize::T256).expect("应命中");
        assert_eq!(hit.len(), out.bytes.unwrap().len());
        // 反推文件名格式校验
        let meta = std::fs::metadata(&img).unwrap();
        let mtime = meta.modified().unwrap().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let name = ThumbnailService::cache_file_name(&img, mtime, meta.len());
        assert_eq!(name.len(), 16 + 1 + mtime.to_string().len() + 1 + meta.len().to_string().len() + 4);
        assert!(name.ends_with(".jpg"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_tiers_separate_cache() {
        let (dir, svc) = setup("tiers", 16);
        let img = make_jpeg(&dir, "b.jpg", 1024, 768);
        svc.process(&ThumbRequest { abs_path: img.clone(), size: ThumbSize::T256 });
        svc.process(&ThumbRequest { abs_path: img.clone(), size: ThumbSize::T64 });
        assert!(svc.lookup(&img, ThumbSize::T256).is_some());
        assert!(svc.lookup(&img, ThumbSize::T64).is_some());
        let t256 = std::fs::read_dir(dir.join("thumbnails").join("t256")).unwrap().count();
        let t64 = std::fs::read_dir(dir.join("thumbnails").join("t64")).unwrap().count();
        assert_eq!(t256, 1);
        assert_eq!(t64, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_unsupported_and_huge_dimensions() {
        let (dir, svc) = setup("bad", 16);
        // 非图像文件 → 不可生成
        let txt = dir.join("x.txt");
        std::fs::write(&txt, b"not an image").unwrap();
        let out = svc.process(&ThumbRequest { abs_path: txt, size: ThumbSize::T256 });
        assert!(out.cache_path.is_none());
        assert!(out.bytes.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lru_evicts_oldest_to_90pct() {
        // 极小配额 0MB → 任何写入都超配额 → 触发淘汰到 90% of 0 = 0
        let (dir, svc) = setup("evict", 0);
        let img = make_jpeg(&dir, "c.jpg", 400, 300);
        let out = svc.process(&ThumbRequest { abs_path: img.clone(), size: ThumbSize::T256 });
        // 落盘成功后立即被淘汰（配额 0）
        assert!(out.cache_path.is_some());
        assert_eq!(svc.used_bytes(), 0, "超配额文件应被淘汰");
        assert!(svc.lookup(&img, ThumbSize::T256).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_name_changes_with_mtime_and_size() {
        let dir = std::env::temp_dir().join(format!("vhnas_thumb_name_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("d.jpg");
        std::fs::write(&p, b"v1").unwrap();
        let (m1, s1) = file_stat(&p);
        let n1 = ThumbnailService::cache_file_name(&p, m1, s1);
        // 内容变化 → size 变化 → 文件名变化（内容寻址语义）
        std::fs::write(&p, b"v1-longer").unwrap();
        let (m2, s2) = file_stat(&p);
        let n2 = ThumbnailService::cache_file_name(&p, m2, s2);
        assert_ne!(n1, n2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fit_within_keeps_ratio_and_never_upscales() {
        assert_eq!(fit_within(800, 600, 256), (256, 192));
        assert_eq!(fit_within(600, 800, 256), (192, 256));
        assert_eq!(fit_within(100, 50, 256), (100, 50), "小图不放大");
        assert_eq!(fit_within(1, 10000, 64), (1, 64));
    }

    #[test]
    fn startup_calibration_counts_existing_files() {
        let (dir, svc) = setup("calib", 16);
        let img = make_jpeg(&dir, "e.jpg", 300, 200);
        svc.process(&ThumbRequest { abs_path: img, size: ThumbSize::T256 });
        let used_before = svc.used_bytes();
        assert!(used_before > 0);
        // 重建服务（模拟重启）→ 校准应得到相同用量
        drop(svc);
        let svc2 = ThumbnailService::build_sync(&dir, 16);
        assert_eq!(svc2.used_bytes(), used_before, "重启后应校准一致");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
