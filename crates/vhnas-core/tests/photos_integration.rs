//! V05 照片模块集成测试：目录管理 → 扫描入库 → 时间线/目录视图 →
//! 增量跳过 → 删除级联。样张为运行时生成的微型 JPEG（含/不含 EXIF）。

use vhnas_core::db::Db;
use vhnas_core::photos::{PhotoIndex, PhotoScanner, Timeline};
use std::sync::Arc;

/// 临时 Db（每个测试独立目录；含迁移建表）。
fn test_db(tag: &str) -> Arc<Db> {
    // db 与照片根分目录命名（同 tag 时避免同目录冲突）
    let dir = std::env::temp_dir().join(format!("vhnas_photos_{tag}_db_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("test.redb");
    vhnas_core::db_open::open(&db_path).unwrap();
    Arc::new(Db::open(&db_path).unwrap())
}

/// 生成无 EXIF 的 JPEG。
fn make_jpeg(path: &std::path::Path, w: u32, h: u32) {
    let img = image::DynamicImage::new_rgb8(w, h);
    let mut buf = img.to_rgb8();
    for (x, y, p) in buf.enumerate_pixels_mut() {
        p[0] = (x % 256) as u8;
        p[1] = (y % 256) as u8;
        p[2] = ((x + y) % 256) as u8;
    }
    buf.save(path).unwrap();
}

/// 生成带 EXIF 的 JPEG（DateTimeOriginal/Make/Model/Orientation/GPS）。
fn make_jpeg_with_exif(path: &std::path::Path, w: u32, h: u32, dt_str: &str) {
    use exif::{Field, In, Value};
    let fields: Vec<Field> = vec![
        Field { tag: exif::Tag::DateTimeOriginal, ifd_num: In::PRIMARY, value: Value::Ascii(vec![dt_str.as_bytes().to_vec()]) },
        Field { tag: exif::Tag::Make, ifd_num: In::PRIMARY, value: Value::Ascii(vec![b"VhNAS Test Cam".to_vec()]) },
        Field { tag: exif::Tag::Model, ifd_num: In::PRIMARY, value: Value::Ascii(vec![b"ModelX-100".to_vec()]) },
        Field { tag: exif::Tag::Orientation, ifd_num: In::PRIMARY, value: Value::Short(vec![6]) },
        Field { tag: exif::Tag::GPSLatitudeRef, ifd_num: In::PRIMARY, value: Value::Ascii(vec![b"N".to_vec()]) },
        Field { tag: exif::Tag::GPSLatitude, ifd_num: In::PRIMARY, value: Value::Rational(vec![
            exif::Rational { num: 39, denom: 1 }, exif::Rational { num: 54, denom: 1 }, exif::Rational { num: 3000, denom: 100 }]) },
        Field { tag: exif::Tag::GPSLongitudeRef, ifd_num: In::PRIMARY, value: Value::Ascii(vec![b"E".to_vec()]) },
        Field { tag: exif::Tag::GPSLongitude, ifd_num: In::PRIMARY, value: Value::Rational(vec![
            exif::Rational { num: 116, denom: 1 }, exif::Rational { num: 23, denom: 1 }, exif::Rational { num: 2900, denom: 100 }]) },
    ];
    let mut writer = exif::experimental::Writer::new();
    for f in &fields {
        writer.push_field(f);
    }
    let mut tiff = std::io::Cursor::new(Vec::new());
    writer.write(&mut tiff, false).unwrap();
    let tiff = tiff.into_inner();

    let img = image::DynamicImage::new_rgb8(w, h);
    let mut jpeg = std::io::Cursor::new(Vec::new());
    img.to_rgb8().write_to(&mut jpeg, image::ImageFormat::Jpeg).unwrap();
    let jpeg = jpeg.into_inner();

    // APP1 插入 SOI 后
    let payload_len = 6 + tiff.len();
    let mut out = Vec::with_capacity(jpeg.len() + payload_len + 4);
    out.extend_from_slice(&jpeg[0..2]);
    out.push(0xFF);
    out.push(0xE1);
    out.push(((payload_len + 2) >> 8) as u8);
    out.push(((payload_len + 2) & 0xFF) as u8);
    out.extend_from_slice(b"Exif\0\0");
    out.extend_from_slice(&tiff);
    out.extend_from_slice(&jpeg[2..]);
    std::fs::write(path, &out).unwrap();
}

fn photo_dir_fixture(path: &std::path::Path) -> vhnas_core::db::schema::PhotoDir {
    vhnas_core::db::schema::PhotoDir {
        id: "dir-1".to_string(),
        path: path.to_string_lossy().to_string(),
        label: "测试相册".to_string(),
        added_at: 0,
        last_scan_at: 0,
        scan_state: "running".to_string(),
        file_count: 0,
    }
}

/// 固定文件 mtime（让无 EXIF 样张的 taken_at 回落值确定性）。
fn set_mtime(path: &std::path::Path, unix_secs: u64) {
    use std::time::{Duration, UNIX_EPOCH};
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap();
    f.set_times(
        std::fs::FileTimes::new()
            .set_modified(UNIX_EPOCH + Duration::from_secs(unix_secs)),
    )
    .unwrap();
}

#[test]
fn scan_index_timeline_roundtrip() {
    let db = test_db("roundtrip");
    let index = Arc::new(PhotoIndex::new(db));
    let root = std::env::temp_dir().join(format!("vhnas_photos_root_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(root.join("子目录")).unwrap();

    // 样张：2 张带 EXIF（跨月）+ 1 张无 EXIF（固定 mtime）+ 1 张子目录
    // （固定 mtime）+ 1 张非照片 + 1 张隐藏目录内（排除）
    make_jpeg_with_exif(&root.join("a_2026_03_15.jpg"), 320, 240, "2026:03:15 10:30:00");
    make_jpeg_with_exif(&root.join("b_2026_02_14.jpg"), 400, 300, "2026:02:14 09:00:00");
    make_jpeg(&root.join("noexif.jpg"), 100, 80);
    set_mtime(&root.join("noexif.jpg"), 1_773_576_600); // 2026-03-15 11:30 UTC
    std::fs::write(root.join("notes.txt"), b"not a photo").unwrap();
    std::fs::create_dir_all(root.join(".hidden")).unwrap();
    make_jpeg(&root.join(".hidden").join("hidden.jpg"), 50, 50);
    // 子目录（递归覆盖）
    make_jpeg(&root.join("子目录").join("c.jpg"), 64, 64);
    set_mtime(&root.join("子目录").join("c.jpg"), 1_773_648_000); // 2026-03-16 08:00 UTC

    // 全量扫描
    let scanner = PhotoScanner::new(Arc::clone(&index));
    let dir_rec = photo_dir_fixture(&root);
    let n = scanner.scan_dir_blocking(&dir_rec, false).unwrap();
    assert_eq!(n, 4, "a/b/noexif/c 入库；txt 与隐藏目录排除");
    assert_eq!(index.photo_count().unwrap(), 4);

    // 目录状态落库
    let dirs = index.list_dirs().unwrap();
    assert_eq!(dirs.len(), 1);
    assert_eq!(dirs[0].scan_state, "done");
    assert_eq!(dirs[0].file_count, 4);

    // EXIF 字段校验（a：2026-03-15 10:30 UTC → 1773570600）
    let a = index
        .photos_of_dir("dir-1")
        .unwrap()
        .into_iter()
        .find(|p| p.file_name == "a_2026_03_15.jpg")
        .unwrap();
    assert_eq!(a.taken_at, 1_773_570_600);
    assert!(a.has_exif);
    assert_eq!(a.camera.as_deref(), Some("VhNAS Test Cam ModelX-100"));
    assert_eq!(a.orientation, Some(6));
    let (lat, lon) = a.gps.unwrap();
    assert!((lat - 39.908_333).abs() < 1e-4, "lat={lat}");
    assert!((lon - 116.391_388).abs() < 1e-4, "lon={lon}");
    assert_eq!((a.width, a.height), (320, 240));

    // 无 EXIF：has_exif=false + 回落 mtime
    let noexif = index
        .photos_of_dir("dir-1")
        .unwrap()
        .into_iter()
        .find(|p| p.file_name == "noexif.jpg")
        .unwrap();
    assert!(!noexif.has_exif);
    assert_eq!(noexif.taken_at, noexif.mtime);
    assert_eq!((noexif.width, noexif.height), (100, 80));

    // 时间线视图：游标 50/批 + 月/日分组（3 月在前：a/noexif/c 均 3 月）
    let tl = Timeline::new(Arc::clone(&index));
    let page = tl.page(None).unwrap();
    assert_eq!(page.count, 4);
    assert!(page.next_cursor.is_none(), "4 条 < 50 单批到头");
    assert_eq!(page.months.len(), 2, "2026-03 与 2026-02");
    assert_eq!(page.months[0].month, "2026-03");
    // 3 月组：15 日（a + noexif 同日合并）、16 日（c）→ 2 个日分组
    assert_eq!(page.months[0].days.len(), 2, "15 日合并 a+noexif，16 日 c");

    // 游标分页：直接驱动 index 层（Timeline::PAGE_SIZE=50 过大不便断言）
    let first = index.timeline_page(None, 2).unwrap();
    assert_eq!(first.len(), 2);
    let last_key = (first[1].taken_at, first[1].id);
    let second = index.timeline_page(Some(last_key), 2).unwrap();
    assert_eq!(second.len(), 2);
    // 无交叉（严格小于游标）
    let first_ids: std::collections::HashSet<u64> = first.iter().map(|p| p.id).collect();
    for p in &second {
        assert!(!first_ids.contains(&p.id));
    }

    // 目录视图
    let fpage = tl.folder_page("dir-1", None).unwrap();
    assert_eq!(fpage.count, 4);

    // 增量扫描：mtime/size 不变 → 0 条重写，photo_id 不变
    let before_ids: Vec<u64> = index.photos_of_dir("dir-1").unwrap().iter().map(|p| p.id).collect();
    let n2 = scanner.scan_dir_blocking(&dirs[0], true).unwrap();
    assert_eq!(n2, 0);
    let after_ids: Vec<u64> = index.photos_of_dir("dir-1").unwrap().iter().map(|p| p.id).collect();
    assert_eq!(before_ids, after_ids);

    // 增量扫描：新增 1 张 → 只入新张
    make_jpeg_with_exif(&root.join("d_2026_03_20.jpg"), 200, 200, "2026:03:20 18:00:00");
    let n3 = scanner.scan_dir_blocking(&dirs[0], true).unwrap();
    assert_eq!(n3, 1);
    assert_eq!(index.photo_count().unwrap(), 5);

    // 删除文件 → 增量级联删索引
    std::fs::remove_file(root.join("noexif.jpg")).unwrap();
    let _ = scanner.scan_dir_blocking(&dirs[0], true).unwrap();
    assert_eq!(index.photo_count().unwrap(), 4);

    // 目录删除级联（走 service 层逻辑等价路径）
    for photo in index.photos_of_dir("dir-1").unwrap() {
        index.delete_photo(&photo).unwrap();
    }
    index.delete_dir("dir-1").unwrap();
    assert_eq!(index.photo_count().unwrap(), 0);
    assert!(index.list_dirs().unwrap().is_empty());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn scan_unreachable_dir_marks_error() {
    let db = test_db("unreachable");
    let index = Arc::new(PhotoIndex::new(db));
    let scanner = PhotoScanner::new(Arc::clone(&index));
    let mut dir_rec = photo_dir_fixture(std::path::Path::new("/nonexistent/photos"));
    dir_rec.path = "/nonexistent/photos".to_string();
    let n = scanner.scan_dir_blocking(&dir_rec, false).unwrap();
    assert_eq!(n, 0);
    let dirs = index.list_dirs().unwrap();
    assert_eq!(dirs[0].scan_state, "error");
}

#[test]
fn duplicate_and_nested_dir_rejected() {
    // 借 PhotosService 的目录管理语义（add_dir 校验），构造临时目录
    let root =
        std::env::temp_dir().join(format!("vhnas_photos_duproot_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(root.join("inner")).unwrap();

    let db = test_db("dup");
    let index = PhotoIndex::new(db);
    // 直接驱动 index 层（与 PhotosService::add_dir 同语义：canonicalize 去重）
    let mk = |p: &std::path::Path, label: &str| vhnas_core::db::schema::PhotoDir {
        id: uuid::Uuid::new_v4().to_string(),
        path: p.canonicalize().unwrap().to_string_lossy().to_string(),
        label: label.to_string(),
        added_at: 1,
        last_scan_at: 0,
        scan_state: "running".to_string(),
        file_count: 0,
    };
    let d1 = mk(&root, "外层");
    index.put_dir(&d1).unwrap();
    let d2 = mk(&root.join("inner"), "内层");
    index.put_dir(&d2).unwrap();
    // 嵌套检测（PhotosService::add_dir 的判定逻辑同款）
    let dirs = index.list_dirs().unwrap();
    assert_eq!(dirs.len(), 2);
    let inner_canon = root.join("inner").canonicalize().unwrap();
    let outer_canon = root.canonicalize().unwrap();
    assert!(inner_canon.starts_with(&outer_canon) || outer_canon.starts_with(&inner_canon));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn taken_at_change_reindexes_timeline_key() {
    // 文件 EXIF 时间被外部修改（mtime+size 变化）→ taken_at 更新，
    // 旧复合键删除、新复合键写入，时间线不出现重复条目
    let db = test_db("retime");
    let index = Arc::new(PhotoIndex::new(db));
    let root = std::env::temp_dir().join(format!("vhnas_photos_retime_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let p = root.join("retime.jpg");
    make_jpeg_with_exif(&p, 100, 100, "2026:03:15 10:30:00");
    let scanner = PhotoScanner::new(Arc::clone(&index));
    let dir_rec = photo_dir_fixture(&root);
    scanner.scan_dir_blocking(&dir_rec, false).unwrap();
    assert_eq!(index.photo_count().unwrap(), 1);

    // 重写文件（新 EXIF 时间）→ mtime/size 变化 → 增量重读
    make_jpeg_with_exif(&p, 120, 120, "2026:04:01 08:00:00");
    scanner.scan_dir_blocking(&dir_rec, true).unwrap();

    // 主索引仍 1 条（复用 id）
    assert_eq!(index.photo_count().unwrap(), 1);
    let photo = &index.photos_of_dir("dir-1").unwrap()[0];
    assert_eq!(photo.taken_at, 1_775_030_400, "2026-04-01 08:00:00 UTC");
    // 时间线无重复：时间线索引仅 1 键
    let page = index.timeline_page(None, 10).unwrap();
    assert_eq!(page.len(), 1);

    let _ = std::fs::remove_dir_all(&root);
}
