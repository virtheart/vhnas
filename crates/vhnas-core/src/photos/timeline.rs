//! 时间线聚合（架构 §1.3 timeline.rs）。
//!
//! **不做预聚合表**：查询时按 `(taken_at, id)` 复合键逆序 range scan
//! （PHOTOS_TAKEN 表天然有序），游标分批 50 条，内存中按「月→日」分组。
//! 千张级全索引游标扫描单批仅物化 50 行，常驻内存 ≈ 0。

use crate::db::schema::PhotoRecord;
use crate::error::CoreError;
use crate::photos::index::PhotoIndex;
use serde::Serialize;
use std::sync::Arc;

/// 每批照片条数（架构 §1.3）。
pub const PAGE_SIZE: usize = 50;

/// 日分组内的单张照片（前端瀑布流卡片）。
#[derive(Debug, Serialize)]
pub struct PhotoCard {
    pub id: u64,
    pub file_name: String,
    pub taken_at: u64,
    pub width: u32,
    pub height: u32,
    pub heic: bool,
}

/// 日分组。
#[derive(Debug, Serialize)]
pub struct DayGroup {
    /// 该日 00:00:00 UTC 的 Unix 秒（前端按本地时区渲染）
    pub date: String,
    pub photos: Vec<PhotoCard>,
}

/// 月分组。
#[derive(Debug, Serialize)]
pub struct MonthGroup {
    /// "YYYY-MM"
    pub month: String,
    pub days: Vec<DayGroup>,
}

/// 时间线一页。
#[derive(Debug, Serialize)]
pub struct TimelinePage {
    pub months: Vec<MonthGroup>,
    /// 下一页游标（复合键字符串 "taken_at:photo_id"）；None = 已到头
    pub next_cursor: Option<String>,
    /// 本批条数
    pub count: usize,
}

/// 时间线查询器。
pub struct Timeline {
    index: Arc<PhotoIndex>,
}

impl Timeline {
    /// 构建查询器。
    #[must_use]
    pub fn new(index: Arc<PhotoIndex>) -> Self {
        Self { index }
    }

    /// 时间线视图：逆序游标分页 + 月/日分组。
    ///
    /// # Errors
    /// DB 读失败时返回错误。
    pub fn page(&self, cursor: Option<(u64, u64)>) -> Result<TimelinePage, CoreError> {
        let photos = self.index.timeline_page(cursor, PAGE_SIZE + 1)?;
        // 多取 1 条判断是否还有下一页
        let has_more = photos.len() > PAGE_SIZE;
        let mut photos: Vec<PhotoRecord> = photos.into_iter().take(PAGE_SIZE).collect();

        let next_cursor = photos.last().map(|p| format!("{}:{}", p.taken_at, p.id));
        let count = photos.len();
        let months = group_by_month(std::mem::take(&mut photos));
        // 无更多数据时游标应为 None（末批游标会指向自身导致空页）
        Ok(TimelinePage {
            months,
            next_cursor: if has_more { next_cursor } else { None },
            count,
        })
    }

    /// 目录视图：单目录逆序分页（同口径分组，便于前端复用渲染）。
    ///
    /// # Errors
    /// DB 读失败时返回错误。
    pub fn folder_page(
        &self,
        dir_id: &str,
        cursor: Option<(u64, u64)>,
    ) -> Result<TimelinePage, CoreError> {
        let photos = self
            .index
            .folder_page(dir_id, cursor, PAGE_SIZE + 1)?;
        let has_more = photos.len() > PAGE_SIZE;
        let mut photos: Vec<PhotoRecord> = photos.into_iter().take(PAGE_SIZE).collect();
        let next_cursor = photos.last().map(|p| format!("{}:{}", p.taken_at, p.id));
        let count = photos.len();
        let months = group_by_month(std::mem::take(&mut photos));
        Ok(TimelinePage {
            months,
            next_cursor: if has_more { next_cursor } else { None },
            count,
        })
    }
}

/// 按「月 → 日」两级分组（照片已按 taken_at 逆序）。
#[must_use]
pub fn group_by_month(photos: Vec<PhotoRecord>) -> Vec<MonthGroup> {
    let mut months: Vec<MonthGroup> = Vec::new();
    for p in photos {
        let (ymd, ym) = date_keys(p.taken_at);
        // 月分组：与上月不同则新建
        if months.last().map(|m| m.month.clone()).as_deref() != Some(ym.as_str()) {
            months.push(MonthGroup {
                month: ym,
                days: Vec::new(),
            });
        }
        let month = months.last_mut().expect("月分组已保证存在");
        // 日分组：与上日不同则新建
        if month.days.last().map(|d| d.date.clone()).as_deref() != Some(ymd.as_str()) {
            month.days.push(DayGroup {
                date: ymd,
                photos: Vec::new(),
            });
        }
        let day = month.days.last_mut().expect("日分组已保证存在");
        day.photos.push(PhotoCard {
            id: p.id,
            file_name: p.file_name,
            taken_at: p.taken_at,
            width: p.width,
            height: p.height,
            heic: p.heic,
        });
    }
    months
}

/// Unix 秒 → ("YYYY-MM-DD", "YYYY-MM")（UTC，前端按需本地化）。
#[must_use]
pub fn date_keys(secs: u64) -> (String, String) {
    // civil-from-days（Howard Hinnant 公式）
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (
        format!("{y:04}-{m:02}-{d:02}"),
        format!("{y:04}-{m:02}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_keys_roundtrip() {
        assert_eq!(
            date_keys(1_773_570_600),
            ("2026-03-15".to_string(), "2026-03".to_string())
        );
        // epoch
        assert_eq!(
            date_keys(0),
            ("1970-01-01".to_string(), "1970-01".to_string())
        );
        // 闰日：2024-02-29 UTC = 1709164800
        assert_eq!(
            date_keys(1_709_164_800),
            ("2024-02-29".to_string(), "2024-02".to_string())
        );
    }

    #[test]
    fn group_order() {
        let mk = |id: u64, taken: u64| PhotoRecord {
            id,
            dir_id: "d".into(),
            rel_path: format!("p{id}.jpg"),
            file_name: format!("p{id}.jpg"),
            size: 1,
            mtime: taken,
            taken_at: taken,
            has_exif: true,
            camera: None,
            width: 100,
            height: 100,
            orientation: None,
            gps: None,
            heic: false,
        };
        // 两天跨月的数据，逆序输入
        let photos = vec![
            mk(1, 1_773_573_000), // 2026-03-15
            mk(2, 1_773_572_000), // 2026-03-15
            mk(3, 1_771_056_000), // 2026-02-15 附近（无需精确）
        ];
        let groups = group_by_month(photos);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].month, "2026-03");
        assert_eq!(groups[0].days.len(), 1);
        assert_eq!(groups[0].days[0].photos.len(), 2);
        assert_eq!(groups[1].month, "2026-02");
    }
}
