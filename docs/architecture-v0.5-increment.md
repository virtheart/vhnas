# VhNAS v0.5 增量架构设计与任务分解

> 作者：架构师 高见远（Bob）
> 输入：`docs/PRD-v0.5-increment.md`（冻结版，Q1–Q7 已拍板）、`docs/architecture.md`（v0.1 架构，接续不重写）、现有代码（crates/vhnas-core、crates/vhnas，commit 8c1ec9a 之后）
> 基线：v0.1 MVP 已验收（RSS 4.6MB / 二进制 1.7MB / 43 集成测试）
> 红线：启用照片模块空闲 RSS ≤ 25MB；macOS 唯一验证平台；前端无构建工具；模板唯一源 `crates/vhnas/templates/`

---

## 0. 增量总览与现状对齐

v0.1 架构的预留点全部按原设计兑现，无需返工：

| v0.1 预留 | v0.5 兑现方式 | 现状核对 |
| --- | --- | --- |
| `Module` trait（`module.rs`：id/name/enabled/init/routes/RouteDesc/shutdown） | photos、backup 模块实现该 trait | 实际代码比 v0.1 文档更进一步：路由经 `RouteDesc` 描述、bin 层注册，`ModuleRegistry::build(factories)` 已可用 ✅ |
| schema 迁移框架（`db/migrate.rs`，CURRENT_SCHEMA_VERSION=1） | 追加 `migrate_v1_to_v2` | 框架就绪，追加步骤即可 ✅ |
| 缩略图服务预留 v0.5 引入 `image` + `kamadak-exif` | 本版引入（见 §3） | Cargo.lock 无 image 依赖，干净引入 ✅ |
| `AppState`（db/config/auth/storage/files/shares） | 追加 thumbs/photos/backup/sftp/smb 服务句柄 | `state.rs` 结构清晰可扩展 ✅ |
| 占位 Dock 图标（photos/media/backup/monitor）+ DesktopConfig.dock_order | 图标转正 + 新窗口应用 | dock_order 已含 8 个应用 id ✅ |
| `read_own_rss()` macOS 返回 0 占位 | R1① 补齐真实实现 | api_system.rs:71 已标注待办 ✅ |

**增量模块定位决策**：photos / backup 是**功能模块**（实现 `Module` trait，走 ModuleRegistry，受模块开关控制）；SMB / SFTP 是**协议服务**（独立 TCP 监听器，不走 axum，不受 Module trait 约束）——由 `ServerConfig` 开关控制、在 `main.rs` 服务装配层启动/停止。理由：协议服务无 Web 路由需求、生命周期与"模块开关"语义不同（PRD 3.2 要求协议可独立开关自定义端口），混入 Module trait 会被迫给 trait 加 start/stop 能力，破坏其简单性。

---

## 1. 增量模块设计

### 1.1 SMB 集成层（R2 POC gated → R3，含降级开关）

**POC 阶段（R2，timebox 3 个工作日）**：

- POC 代码放 **一次性 spike crate `crates/poc-smb`**（workspace 成员，`[[bin]] poc-smb`，不进发布二进制）；POC 通过后该 crate 保留供回归参考、不参与 release 构建（`default-members` 排除）。
- POC 直接依赖 `smb-server = "0.4"`，挂一个最小共享目录，跑下表判定项，产出 `docs/smb-poc-report.md`（含 RSS 采样数据）交主理人记录 go/no-go。

**POC 判定标准（go/no-go，全部满足 = go）**：

| # | 判定项 | 通过标准 |
| --- | --- | --- |
| 1 | macOS Finder 挂载 | ⌘K `smb://127.0.0.1:8445/share` 挂载成功，可浏览目录树 |
| 2 | 大文件连续读写 | ≥10GB 单文件写入 + 读回，千兆局域网 ≥ 90MB/s（本地回环 ≥ 300MB/s，作为下位替代口径） |
| 3 | 断连恢复 | 客户端 abrupt 断开（kill 传输进程 / 拔网线模拟）后重连，服务端无残留锁、无 panic |
| 4 | 中文/特殊字符文件名 | 用测试数据文件名（含中文、空格、emoji）创建/列举/读写/删除全部成功 |
| 5 | 内存开销 | 空闲会话态进程 RSS 增量 ≤ 2MB；单客户端传输中增量 ≤ 8MB 且传输后归还 |
| 6 | 后端适配性 | `smb-server` 的存储后端 trait 能在不整文件缓存的模式下对接 VhNAS FileService（定性判定，见下） |

**Go 路由（R3 正式集成）**：

- `vhnas-core/src/service/smb/`：
  - `mod.rs`：`SmbService`——持有 `smb_server::Server` 实例、监听 8445（`ServerConfig.smb_port` 可配）、`start()/stop()`、连接注册到 ConnRegistry（§1.8）。
  - `backend.rs`：实现 `smb-server` 的 FileSystem trait → `VhNasFsBackend`：共享目录 = 全部存储根（share name = root label）；所有路径操作过 `PathGuard`；读写流式对接 FileService 同款 64KB chunk 语义，**禁止 backend 内整文件缓存**。
  - `auth.rs`：认证桥接——SMB 会话建立时回调 `AuthService`（用户名 admin + argon2 校验），复用登录锁定计数。
- **降级开关**：`ServerConfig.smb_mode: "crate" | "system" | "off"`。POC no-go → 置 `"system"`：`SmbService` 不启动监听，改为 `smb_degraded.rs` 提供状态探测（检测 macOS 系统共享是否开启 + 指引文案），`/api/settings/services` 返回降级说明，Web 端服务分区展示引导。**该字段是编译期 feature + 运行时配置双保险**：no-go 时 cargo feature `smb` 关闭（不编译 smb-server 全家桶），运行时配置仅剩 `"system"|"off"`。

### 1.2 SFTP 服务层（R4）

`vhnas-core/src/service/sftp/`（russh 非 HTTP，可放 core；bin 层仅 main.rs 接线）：

- `mod.rs`：`SftpService`——`russh::server` 实例，监听 8323（`ServerConfig.sftp_port` 可配），开关 `ServerConfig.sftp_enabled`。
- `hostkey.rs`：首次启动生成 Ed25519 host key 存 `<data_dir>/hostkey_ed25519`（russh-keys API），指纹输出到日志。
- `auth.rs`：russh `server::Handler::auth_password` → `AuthService`（spawn_blocking 中 argon2 校验），失败计入锁定；仅支持 password 认证（v0.1 无多用户，publickey 留 v1.0）。
- `session.rs`：会话管理——并发上限 **8**（`ServerConfig.sftp_max_sessions`），每连接注册 ConnRegistry（IP/协议=SFTP/开始时间），支持强制断开（abort channel）；`Semaphore` 限流。
- `fs_bridge.rs`：实现 russh-sftp 的文件系统接口 → 路径映射：SFTP 虚拟根 `/` 下每个子目录 = 一个存储根（名称 = root label）。**新增约束：存储根 label 全局唯一**（`add_root` 校验冲突返回 3002 Conflict；历史冲突自动加 `-2` 后缀）。解析顺序：`/{label}/rel...` → 查 root → `PathGuard::resolve_existing` → std::fs 同步 IO 放 `spawn_blocking` + 有界 channel 回传，64KB chunk，不整文件缓冲。
- 验收对齐：scp/rsync 实传测试数据 1.9GB mp4 成功。

### 1.3 照片模块（R5，Module trait 转正）

`vhnas-core/src/photos/`（独立子模块而非 service/，因其含扫描器+索引+聚合三件套）：

- `mod.rs`：`PhotosModule` 实现 `Module` trait——`enabled()` 读 `ModulesConfig.photos`；`init()` 加载 PHOTO_DIRS 表 + 校验目录可达；`routes()` 声明 RouteDesc；`shutdown()` abort 扫描任务。
- `scanner.rs`：后台扫描任务（`spawn_tasks` 语义由 bin 层 spawn，模块持有 JoinHandle）：
  - 触发：模块启用时全量扫（千张 ≤ 5 分钟口径）；运行中每 10 分钟增量扫（mtime+size 比对，变更才重读 EXIF）；目录删除 → 级联删索引行。
  - 流程：`walkdir` 风格手写递归（不引入 walkdir crate，`std::fs::read_dir` 递归 + 跳过隐藏目录）→ 扩展名过滤（jpg/jpeg/png/heic/heif，**heic v0.5 只索引不生成缩略图**，macOS 系统解码不可用，明确标注）→ 逐文件：`kamadak-exif` 读拍摄时间/相机/朝向/GPS → `image` **只读头部取宽高**（`ImageReader::into_dimensions()`，不解码全图）→ 写 PHOTOS 表。单文件处理完即释放，无批量驻留。
  - 扫描状态：PHOTO_DIRS 记录 `last_scan_at/file_count/scan_state(running|done|error)`，供 UI 进度展示。
- `index.rs`：redb 读写封装（表设计见 §2）。
- `timeline.rs`：时间线聚合——**不做预聚合表**，查询时按 `(taken_at, id)` 逆序 range scan（PHOTOS_TAKEN 表天然有序），游标分批 50 条，内存中按「月→日」分组返回。千张级全索引游标扫描单批仅物化 50 行，常驻内存 ≈ 0。
- 无 EXIF 文件：taken_at 回落文件 mtime，`has_exif: false` 标记。
- bin 层 `routes/api_photos.rs`：列表（timeline/folder 双视图 + 游标）、详情（EXIF）、缩略图代理、分享入口（复用 ShareService）。

### 1.4 缩略图基础服务（R5④，独立服务，双消费方）

`vhnas-core/src/service/thumbnail.rs`（独立于 photos 模块——文件管理窗口对任意图像文件复用）：

- **解码队列**：`tokio::sync::mpsc` 请求队列 + `Semaphore(2)` 并发上限（对齐 PRD ≥20 张/秒、避免与扫描争 IO）；单张解码在 `spawn_blocking`，解码完即释放像素缓冲，**不缓存解码结果**。
- **两档尺寸**：`t256`（瀑布流，256px 长边）、`t64`（列表，64px）；`image::imageops::thumbnail()`（DCT 快速缩放，内存友好）→ JPEG quality 80 编码落盘。
- **磁盘 LRU**：缓存目录 `<data_dir>/thumbnails/{t256,t64}/`；文件名 = `format!("{:016x}_{mtime}_{size}.jpg", hash(abs_path))`（std `DefaultHasher`，不引入 hash crate）；配额默认 **1GB**（Q7，`ModulesConfig.thumb_cache_mb` 可配）：
  - 命中：读文件前 `touch` 更新 mtime（访问时间代理，零额外元数据）；
  - 容量记账：内存计数器（`AtomicU64`）+ 启动时扫描目录校准；
  - 淘汰：超配额时按 mtime 升序删除最旧，直到低于配额的 90%（防抖）。
- **解压炸弹防护**：`ImageReader::limits()` 设 max width/height 16384、max alloc 256MB。
- 命中路径零解码：handler 查缓存文件存在（Hash+ 文件名可反推）→ 直接流式返回。

### 1.5 备份调度器（R8，P1）

`vhnas-core/src/service/backup/`：

- `model.rs`：`BackupTask { id, name, source_path(外部绝对路径), target_root_id, target_rel(默认 "backups/<task_id>"), period(Hourly|Daily|Weekly), anchor(执行锚点，如 Daily@02:00), enabled, last_run_id }`；`BackupRun { task_id, run_id, started_at, finished_at, status(Running|Success|Failed|Cancelled), files_copied, bytes_copied, error }`。
- `scheduler.rs`：**单调度任务**（模块 spawn）每 60s tick：收集到期任务 → **全局串行队列**（`Mutex<VecDeque>` + 同时仅 1 个执行），执行前 check 前一任务完成，绝不与照片扫描并发启动（错峰：调度 tick 时若 photos scanner 在跑则顺延一个 tick）。
- `engine.rs`：增量判定 = 源文件 `(mtime, size)` vs 目标文件（stat 比对，不存清单——目标即真实副本，零额外元数据）；差异文件 64KB chunk 拷贝到临时名 `.vhnas_bak_tmp_` → rename 原子替换；源删除的文件**不删除**目标副本（v0.5 语义：只增备份，防误删扩散，文档明示）。空目录也复制。单文件失败记入 run.error 继续其余。
- 执行记录写 BACKUP_RUNS 表（§2），失败任务 `POST /api/backup/runs/{id}/retry` 手动重跑。
- 调度器 `spawn_blocking` 侧统计 + ConnRegistry 式任务注册，`/api/system/status` 可见。

### 1.6 初始化向导（R6）

- **首启检测**：启动时 `AuthService.ensure_admin()` 后校验：USERS 表密码是否仍为默认（`verify_password("admin", hash)`，单次 argon2 ≈ 50ms，可接受）→ 结果存 META `KEY_DEFAULT_PASSWORD`；`KEY_WIZARD_DONE`（META）缺失且 default_password=true → `needs_wizard=true`。
- API：`GET /api/wizard/status`（免登录返回 needs_wizard）；`POST /api/wizard/complete`（三步结果一并提交：新密码 + 首个存储根 + 模块开关选择；服务端逐步校验：密码 ≥8 位（Q6）、路径可读写）→ 写 META 标记 + default_password=false。`POST /api/auth/password`（v0.1 已有）同步收紧为 ≥8 位。
- 前端：`wizard.js` 全屏模态三步（改密 → 加存储根 → 勾模块），「稍后设置」跳过非强制步骤（仅改密步强制）。

### 1.7 安全设置 API 与密码规则（R1）

- `GET/PUT /api/settings/security`：读写 `SecurityConfig`（字段已存在，v0.1 无 API 暴露），PUT 后**热生效**（AuthService 持 `RwLock<SecurityConfig>` 替代现在的 clone 快照——auth.rs 小改）。
- 密码规则统一：新密码 ≥ 8 位（change_password + wizard + SMB/SFTP 无涉）。旧密码不受影响。

### 1.8 系统监控与连接管理（R9）

- sysinfo feature 扩 `"network"`；RingBuffer 追加 `rx_bps/tx_bps` 两序列（容量不变 300）。
- `ConnRegistry`（core 新增 `util/conn_registry.rs`）：`Mutex<HashMap<u64, ConnEntry{protocol, peer_ip, connected_at, label}>>` + 自增 id；HTTP/WebDAV 由请求日志中间件登记（请求结束移除）、SFTP 由 session.rs 登记、SMB 由 backend 会话钩子登记。
- 断开能力：SFTP 支持（abort channel）；SMB 依 POC 结果（crate API 支持则支持，否则 UI 置灰）；HTTP 请求级连接不支持（语义为"请求"非"连接"）。
- `/api/system/status` 服务面板扩展 SMB/SFTP 行（enabled/listening/port/sessions）。

### 1.9 文件管理增强（R7，前端为主）

- 拖拽批量上传：前端队列（并发 ≤ 3）循环既有流式 PUT `?filename=`（R1 增量：PUT `/api/files/content` 支持多文件入参由前端循环发起，后端不变）；`.vhnas_tmp_` 临时名机制沿用。
- 多选批量删除/移动：前端循环既有 API；**批量下载**：前端逐个触发下载（R12 zip 顺延）。
- 上传进度条：XHR `upload.onprogress`，口径复用请求日志耗时。
- 服务分区：系统设置窗口新增「服务」分区（SMB/SFTP/WebDAV 开关、端口、状态、降级引导文案）。

---

## 2. redb schema v1 → v2 变更清单

**新增表（`db/schema.rs` 追加，`migrate.rs` 追加 `(2, migrate_v1_to_v2)`，CURRENT_SCHEMA_VERSION=2）**：

| 表名 | 键类型 | 值类型 | 记录结构 | 说明 |
| --- | --- | --- | --- | --- |
| `PHOTO_DIRS` | `&str`(dir_id) | `&str` | `PhotoDir { id, path, label, added_at, last_scan_at, scan_state, file_count }` | 显式添加的照片目录（Q2） |
| `PHOTOS` | `u64`(photo_id) | `&str` | `PhotoRecord { id, dir_id, rel_path, file_name, size, mtime, taken_at, has_exif, camera, width, height, orientation, gps: Option<(f64,f64)>, heic: bool }` | 主索引；PHOTO_SEQ 自增存 META |
| `PHOTOS_TAKEN` | `(u64 taken_at, u64 photo_id)` | `&str`(恒 "") | — | 时间线索引：逆序 range scan 即时间线；taken_at 无 EXIF 回落 mtime |
| `BACKUP_TASKS` | `&str`(task_id) | `&str` | `BackupTask`（§1.5） | 备份任务定义 |
| `BACKUP_RUNS` | `(&str task_id, u64 run_id)` | `&str` | `BackupRun`（§1.5） | 执行记录；前缀 range scan = 单任务历史；BACKUP_RUN_SEQ 存 META |

**CONFIG 键扩展（serde `#[serde(default)]` 保证 v1 数据兼容，不占迁移）**：

| 键 | 变更 |
| --- | --- |
| `"server"` | `ServerConfig` 新增字段（全部 `#[serde(default)]`）：`smb_enabled: bool=false`、`smb_port: u16=8445`、`smb_mode: String="crate"`、`sftp_enabled: bool=false`、`sftp_port: u16=8323`、`sftp_max_sessions: u32=8`、`webdav_max_upload_bytes: u64=5GiB`（Q4） |
| `"modules"` | `ModulesConfig` 新增：`photo_dirs: Vec<PhotoDirCfg{ id, path, label }>`、`thumb_cache_mb: u32=1024`（Q7） |
| `"backup"`（新） | `BackupConfig { enabled: bool=true, max_runs_kept: u32=50 }` |

**META 键新增**：`photo_seq`、`backup_run_seq`、`wizard_done`、`default_password`。

**迁移步骤 `migrate_v1_to_v2`**：一个写事务内 open 全部 5 张新表（redb open 即建表，无数据搬运）→ commit。无存量数据转换（v0.1 无照片/备份），迁移幂等可重试，沿用既有框架不变。

---

## 3. 数据流 / 时序图

### 3.1 照片扫描 → 缩略图 → 时间线查询

```mermaid
sequenceDiagram
    autonumber
    participant U as 用户(Web)
    participant API as api_photos
    participant SC as Scanner(后台)
    participant IDX as PHOTOS/PHOTOS_TAKEN(redb)
    participant EX as kamadak-exif
    participant TQ as ThumbnailQueue
    participant TS as ThumbnailService
    participant FS as 磁盘(thumbnails/)

    Note over SC,FS: 后台扫描（模块启用 / 每10分钟增量）
    SC->>SC: read_dir 递归, 过滤 jpg/png/heic
    SC->>EX: 读 EXIF(拍摄时间/相机/GPS)
    SC->>SC: image 只读头部取宽高(不解码全图)
    SC->>IDX: 比对(mtime,size)→写 PhotoRecord + PHOTOS_TAKEN 索引行
    SC->>TQ: 投递缩略图请求(photo_id, path, 256px)
    TQ->>TS: Semaphore(2) 调度, spawn_blocking 解码
    TS->>FS: 缓存命中? 命中直接返回
    TS->>TS: 解码(limits 防炸弹)→thumbnail(256)→JPEG q80
    TS->>FS: 写 thumbnails/t256/{hash}_{mtime}_{size}.jpg
    TS->>TS: LRU 记账, 超配额淘汰最旧

    Note over U,FS: 前端浏览（瀑布流懒加载）
    U->>API: GET /api/photos?view=timeline&cursor=...
    API->>IDX: PHOTOS_TAKEN 逆序 range scan 50 行
    API->>IDX: 按 photo_id 批量读 PhotoRecord
    API-->>U: 月/日分组 + 50 缩略图 URL(游标)
    U->>API: GET /api/photos/{id}/thumb?size=256
    API->>FS: 查缓存文件→命中流式返回(零解码)
```

### 3.2 SMB POC go/no-go 决策流

```mermaid
flowchart TD
    A[启动 POC: crates/poc-smb<br/>timebox 3 工作日] --> B{6 项判定标准<br/>Finder挂载/10GB读写/断连恢复<br/>中文文件名/RSS≤2MB/后端适配}
    B -- 全部通过 --> C[go: 记录 docs/smb-poc-report.md]
    C --> D[feature smb 开启<br/>SmbService 集成 crate 方案]
    D --> E[验收: Finder 实测 + 传输速率]
    B -- 任一项 3 天内不可修复 --> F[no-go: 记录失败项与证据]
    F --> G[smb_mode=system 降级路由<br/>feature smb 关闭, 不编译 smb-server]
    G --> H[引导启用 macOS 系统文件共享<br/>指向存储根, Web 展示共享状态]
    H --> E
    E --> I[主理人记录最终选型<br/>v1.0 定型依据]
```

### 3.3 备份调度

```mermaid
sequenceDiagram
    autonumber
    participant S as Scheduler(每60s tick)
    participant Q as 串行队列(全局1并发)
    participant E as Engine
    participant SRC as 源目录(外部路径)
    participant DST as 存储根/backups/<task_id>
    participant DB as BACKUP_RUNS(redb)

    S->>S: 扫描到期任务(period+anchor)
    S->>S: photos 扫描中? → 顺延一个 tick
    S->>Q: 入队到期任务
    Q->>E: 取队首(同时仅1个)
    E->>DB: 写 BackupRun{status=Running}
    loop 逐文件 walk
        E->>SRC: stat(mtime,size)
        E->>DST: stat 目标
        alt 差异(新增/变更)
            E->>SRC: 64KB chunk 读
            E->>DST: 写 .vhnas_bak_tmp_ → rename 原子替换
        end
    end
    E->>DB: 更新 Run{status, files, bytes, error}
    E->>Q: 释放, 取下一个或空转
    Note over E,DB: 失败任务: UI 手动 retry → 重新入队
```

---

## 4. 文件清单（仅增量，全相对 VhNAS/）

```
Cargo.toml                                # 改：workspace.dependencies 增 russh/russh-sftp/smb-server(可选feature)/image/kamadak-exif；default-members 排除 poc-smb
crates/poc-smb/                           # 新：POC spike（[[bin]] poc-smb，含 Cargo.toml + src/main.rs，一次性）
crates/vhnas-core/
  Cargo.toml                              # 改：新依赖 + [features] smb/sftp
  src/lib.rs                              # 改：声明 photos / module_impl
  src/config.rs                           # 改：ServerConfig/ModulesConfig 扩展字段 + BackupConfig
  src/db/schema.rs                        # 改：5 张新表 + 记录结构体 + META 键
  src/db/migrate.rs                       # 改：migrate_v1_to_v2 + CURRENT_SCHEMA_VERSION=2
  src/service/auth.rs                     # 改：security 配置热生效(RwLock)
  src/service/thumbnail.rs                # 新：缩略图基础服务（队列/LRU/两档）
  src/service/sftp/{mod.rs,auth.rs,session.rs,fs_bridge.rs}   # 新：SFTP（feature sftp）
  src/service/smb/{mod.rs,backend.rs,auth.rs}                 # 新：SMB crate 路由（feature smb，gated）
  src/service/smb_degraded.rs             # 新：SMB 降级路由（系统共享引导 + 状态探测）
  src/service/storage_service.rs          # 改：add_root label 唯一性校验
  src/photos/{mod.rs,scanner.rs,index.rs,timeline.rs}         # 新：照片模块
  src/module_impl/{mod.rs,photos.rs,backup.rs}                # 新：Module trait 实现装配
  src/util/conn_registry.rs               # 新：连接登记表
crates/vhnas/
  src/main.rs                             # 改：服务装配（sftp/smb 启停、module factories、wizard 检测）
  src/state.rs                            # 改：AppState 增 thumbs/photos/backup/conns 句柄
  src/server.rs                           # 改：新路由注册
  src/routes/api_photos.rs                # 新：照片 API
  src/routes/api_backup.rs                # 新：备份 API
  src/routes/api_wizard.rs                # 新：向导 API
  src/routes/api_settings.rs              # 改：security/services API
  src/routes/api_system.rs                # 改：真实 RSS(macOS proc_pidinfo) + 服务面板 + 连接列表
  src/middleware/log.rs                   # 改：ConnRegistry 登记
  templates/desktop.html                  # 改：Dock 图标转正、向导挂载点
  templates/wizard.html                   # 新
  templates/privacy? 无                    # —
  static/js/apps-photos.js                # 新：照片窗口（瀑布流/详情/分享）
  static/js/apps-backup.js                # 新：备份窗口
  static/js/wizard.js                     # 新：三步向导
  static/js/apps-files.js                 # 改：拖拽上传队列/多选工具条
  static/js/apps-settings.js              # 改：安全设置 + 服务分区
  static/css/apps-photos.css              # 新
docs/smb-poc-report.md                    # 新：POC 报告（R2 产出）
```

---

## 5. 任务列表（按实现顺序，11 项；规模 S/M/L）

| # | 任务 | 规模 | 涉及文件 | 依赖 |
| --- | --- | --- | --- | --- |
| V01 | **SMB POC（gated 门禁，timebox 3 工作日）**：spike crate 挂最小共享 → 跑 6 项判定 → 出报告 → 主理人记录 go/no-go | M | `crates/poc-smb/*`, `docs/smb-poc-report.md` | — |
| V02 | **schema v1→v2 + 配置/安全基座**：5 张新表 + 迁移步骤、ServerConfig/ModulesConfig 扩展、SecurityConfig 热生效、security API、密码 ≥8 位、wizard 后端 API、WebDAV 5GB 上限、add_root label 唯一化 | M | `db/schema.rs`, `db/migrate.rs`, `config.rs`, `service/auth.rs`, `service/storage_service.rs`, `routes/api_settings.rs`, `routes/api_wizard.rs`, `routes/api_auth.rs`, 单测 | — |
| V03 | **缩略图基础服务**：解码队列（并发2）、两档尺寸、磁盘 LRU（1GB 配额）、解压炸弹防护、缓存命中零解码路径 + 单测 | M | `service/thumbnail.rs`, `state.rs`（接线） | V02 |
| V04 | **SFTP 服务**：russh server + hostkey + 认证桥接（锁定复用）+ 会话上限 + fs_bridge（PathGuard/流式）+ main 接线 + 8323 + ConnRegistry + scp/rsync 实测 | L | `service/sftp/*`, `util/conn_registry.rs`, `main.rs`, `state.rs` | V02（与 V03/V04 无交叉可并行） |
| V05 | **照片模块（扫描+索引+API）**：PhotosModule 转正、扫描器（EXIF/头部宽高/增量）、PHOTOS/PHOTOS_TAKEN 读写、时间线游标聚合、api_photos、缩略图代理接入 V03 | L | `photos/*`, `module_impl/photos.rs`, `routes/api_photos.rs` | V02, V03 |
| V06 | **照片窗口前端**：瀑布流懒加载（50/批）、时间线/文件夹切换、详情层 EXIF 抽屉、多选批量分享（复用 /s）、Dock 图标转正 | L | `static/js/apps-photos.js`, `static/css/apps-photos.css`, `templates/desktop.html` | V05 |
| V07 | **SMB 集成或降级路由（gated by V01 结论）**：go → SmbService + VhNasFsBackend + 认证桥接（feature smb）；no-go → smb_degraded 引导 + 状态探测；两者均含服务分区 UI + 状态 API | go: L / no-go: M | `service/smb/*` 或 `service/smb_degraded.rs`, `main.rs`, `apps-settings.js` | V01, V02 |
| V08 | **备份模块**：BackupModule + 串行调度器 + 增量引擎（mtime+size / 原子 rename）+ BACKUP_RUNS 记录 + api_backup + 备份窗口前端（任务卡片/历史抽屉/重试） | L | `service/backup/*`, `module_impl/backup.rs`, `routes/api_backup.rs`, `static/js/apps-backup.js` | V02 |
| V09 | **监控与连接管理**：macOS 真实 RSS、sysinfo network feature、rx/tx 环形序列、ConnRegistry 全协议登记 + 强断（SFTP）、服务面板扩展、连接列表 API/UI | M | `routes/api_system.rs`, `middleware/log.rs`, `service/sftp/session.rs`, `apps-monitor.js` | V04, V07（面板行依赖协议服务落地；核心可先行） |
| V10 | **文件管理增强 + 向导前端**：拖拽上传队列（≤3）/多选工具条/进度条/失败重试；wizard.js 三步模态 + 首启触发联动 | M | `apps-files.js`, `wizard.js`, `templates/wizard.html`, `templates/desktop.html` | V02（API 已就绪），与 V05–V08 并行 |
| V11 | **集成收尾与内存验收**：全模块启用联调、空闲 RSS ≤ 25MB 采样（vmmap 比对）、缩略图吞吐 ≥20 张/秒实测、千张扫描 ≤5 分钟、分享管理窗口（R10，S 规模顺手）、QA 交接 | M | 全局 + `docs/architecture-v0.5-increment.md` 回填实测值 | V05–V10 全部 |

关键路径：**V01（POC 门禁，最先启动）→ V07**；并行主干 V02 → V03 → V05 → V06 → V11；V04（SFTP）与 V02 后全程并行；V08、V10 浮动填充排期。POC 结果 3 个工作日内产出，若 no-go，V07 降级为 M 且不阻塞任何下游。

依赖图：

```mermaid
graph TD
    V01[V01 SMB POC gated] --> V07[V07 SMB 集成/降级]
    V02[V02 schema/安全基座] --> V03[V03 缩略图服务]
    V02 --> V04[V04 SFTP 服务]
    V02 --> V08[V08 备份模块]
    V02 --> V10[V10 文件增强+向导前端]
    V03 --> V05[V05 照片模块]
    V05 --> V06[V06 照片窗口前端]
    V04 --> V09[V09 监控与连接]
    V07 --> V09
    V05 --> V11[V11 集成收尾+内存验收]
    V06 --> V11
    V07 --> V11
    V08 --> V11
    V09 --> V11
    V10 --> V11
```

---

## 6. 依赖包清单（增量，含体积/内存影响评估）

```toml
# ---- workspace 新增（vhnas-core）----
kamadak-exif = "0.6"                # EXIF 读取，纯 Rust，~100KB 产物
image    = { version = "0.25", default-features = false, features = ["jpeg", "png"] }
         # 仅 jpeg/png 解码器；禁 gif/webp/avif/qoi 等 → 产物 +1.2MB 左右；
         # heic 不支持（只索引不缩略，已明示）
russh    = "0.63"                   # [feature sftp] SSH 服务端
russh-sftp = "2.4"                  # [feature sftp] SFTP 子系统
smb-server = "0.4"                  # [feature smb, gated by V01 POC] SMB2/3 服务端

# ---- bin（vhnas）----
# russh/russh-sftp/smb-server 亦在 bin 声明（main 接线）或经 core re-export，二选一由工程师定，
# 建议 core 持实现、bin 仅 core 类型，避免重复声明。
```

| 依赖 | 二进制增量（opt-level=z 估算） | 运行内存影响 | 风险 |
| --- | --- | --- | --- |
| `russh` + `russh-sftp` | +1.5–2.5MB（含加密栈 russh-cryptovec/rand/async-trait；关闭 flate2 压缩 feature） | 空闲 +1–2MB 常驻；每会话 ~200KB；会话上限 8 → 峰值受控 | 低（活跃维护） |
| `smb-server` 0.4 | +1–2MB（x25519-dalek/aes/hmac 等） | 空闲 +~1MB（POC 实测为准，≤2MB 为 go 条件） | **高（唯一版本、140 下载）→ V01 POC 门禁** |
| `image` 0.25（jpeg+png） | +1.2MB | 常驻 ~0.5MB；解码瞬时 10–30MB/张（12MP RGB），spawn_blocking 解码完即释放，并发 2 → 峰值上限 ~60MB 瞬时、必须归还（对齐 v0.1 上传 27MB 瞬时先例口径） | 低 |
| `kamadak-exif` 0.6 | +0.1MB | 可忽略 | 低 |
| sysinfo 增 `network` feature | +0.1MB | +每网卡统计结构，可忽略 | 低 |

预算结论：全启用（photos + sftp + smb crate）预估空闲 RSS ≈ 4.6（基线）+ 2–4（photos/索引）+ 1–2（russh）+ 1–2（smb）≈ **10–13MB，对 25MB 红线留有 2 倍余量**；缩略图/扫描为瞬时峰值且归还。

---

## 7. 共享知识（跨文件约定，v0.5 追加项）

1. **端口默认值**：Web/API 8322、SMB 8445、SFTP 8323（Q5 定案；全部 `ServerConfig` 可配）。
2. **错误码段扩展**：沿用 1xxx 认证 / 2xxx 参数 / 3xxx 存储·文件 / 9xxx 内部；新增 **5xxx 照片/缩略图**（5001 目录不可达、5002 不支持的图像格式）、**6xxx 备份**（6001 源路径不可读、6002 任务正在运行）、**7xxx 协议服务**（7001 服务未启用、7002 会话数已达上限）。CoreError 新增变体随段归属。
3. **模块注册顺序**（ModuleRegistry factories，bin 层固定）：`photos` → `backup`。顺序即 init 顺序，backup 调度器启动晚于 photos 扫描器，保证错峰逻辑可查询扫描状态。
4. **缓存/数据目录布局**：`<data_dir>/{vhnas.redb, trash/, wallpaper/, thumbnails/{t256/,t64/}, hostkey_ed25519}`。缩略图缓存可整目录删除自愈（下次访问重建）。
5. **schema 纪律**：JSON 记录新增字段一律 `#[serde(default)]`（老记录兼容读取）；结构性变更必须走迁移（CURRENT_SCHEMA_VERSION=2）。redb 复合键 `(u64,u64)`、`(&str,u64)` 直接用元组 Key，值恒空串的纯索引表值字段忽略。
6. **IO 红线沿用**：所有新增传输路径（SFTP/SMB/备份拷贝/缩略图读取）64KB chunk 流式，禁止整文件缓冲；解码像素缓冲用完即弃。协议桥接层若 crate API 强制同步 IO，一律 `spawn_blocking` + 有界 channel。
7. **前端红线沿用**：无构建工具、模板唯一源 `crates/vhnas/templates/`、静态资源 rust-embed 内嵌 gzip、新窗口应用 JS 命名 `apps-{app}.js` 并登记 DesktopConfig.dock_order 默认序。
8. **路径约定**：照片索引内 `rel_path` 一律相对 photo_dir 根、`/` 分隔；落盘前过 PathGuard（photo_dir 本身是绝对路径，等价于一个只读存储根的用法，不进 StorageRoot 列表）。

---

## 8. 待明确事项

1. **smb-server 同步/异步 API 形态**：0.4.0 文档稀薄，其 Server 是否自带运行时/线程模型需 POC 首日确认；若与 tokio 集成需要桥接线程，内存评估以 POC 实测为准（已纳入判定项 5/6）。
2. **HEIC 缩略图**：v0.5 仅索引不生成缩略图（`image` crate 不支持）；若 QA 样张含 HEIC，瀑布流显示占位图标。macOS 系统级解码（CGImageSource）作为 v0.6 候选，待明确。
3. **SMB 强制断开**：取决于 smb-server 会话管理 API 暴露程度，POC 报告中给出结论；不支持则连接列表中 SMB 行断开按钮置灰（v0.5 可接受）。
4. **备份源与照片目录重叠**：同一目录既是照片目录又是备份源时行为无冲突（互不干扰），但重复 IO；暂不做互斥检测，待用户反馈决定是否提示。
