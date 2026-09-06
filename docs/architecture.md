# VhNAS v0.1 MVP 系统架构设计与任务分解

> 作者：架构师 高见远（Bob）
> 输入：`docs/PRD.md`（评审修订后）、`docs/PRD-review.md`
> 范围：v0.1 MVP（核心服务框架 + 基础存储管理 + Web 管理端基础页面 + WebDAV + HTTP 文件共享 + 基础认证 + 核心 REST API + 跨平台编译与内存优化）
> 硬约束：纯 Rust、单二进制、进程空闲 RSS ≤ 20MB、不引入 Node 构建链、不含照片 / 影视 / SMB / SFTP

---

## 1. 实现方案与框架选型

### 1.1 核心技术挑战

1. **20MB 内存预算**：所有依赖必须裁剪到最小 feature set；运行时线程数、缓冲区、缓存全部要有显式上限。
2. **单端口复用**：Web 管理页面、REST API、WebDAV、HTTP 文件分享共用一个 axum 实例与监听端口。
3. **WebDAV 协议实现**：需要在 axum 上支持 PROPFIND / MKCOL / COPY / MOVE / LOCK 等非标准 HTTP 方法。
4. **无 SQL 数据库的持久化**：配置、用户、分享、回收站元数据全部落在 redb 单文件 KV。
5. **跨平台**：Windows / macOS / Linux 三端编译，文件路径处理必须统一抽象。

### 1.2 选型确认（版本 + feature 开关）

| 层 | 选型 | 版本 | feature 决策 |
| --- | --- | --- | --- |
| 异步运行时 | `tokio` | 1.47 | `default-features = false`，仅启用 `rt-multi-thread, macros, net, fs, io-util, time, signal, sync`；**不启用** `full`、`parking_lot`、`tracing` feature。运行时固定 `worker_threads = 2`（NAS 单用户场景足够，每个 worker 线程栈是实际内存开销） |
| HTTP 框架 | `axum` | 0.8.9 | `default-features = false`，仅启用 `http1, tokio, json, query, form`；**禁用** `multipart`（上传走流式 PUT/POST 原始 body，避免引入 multer）、`original-uri`、`matched-path`、`ws`、`http2`（v0.1 明文局域网场景 HTTP/1.1 足够，省 SNI/ALPN 相关开销） |
| 中间件 | 不引入 `tower-http` | — | 静态资源由 rust-embed handler 自行返回；压缩、CORS、trace 等 v0.1 均不需要，自写一个轻量请求日志中间件（约 30 行）代替 TraceLayer，避免 tower-http 拖入十余个传递依赖 |
| 模板 | `askama` | 0.14 | 启用 `with-axum` feature（模板可直接作为 handler 返回值），编译期渲染零运行时开销 |
| 静态资源内嵌 | `rust-embed` | 8.7 | 启用 `compression`（内嵌前 gzip），运行时按 ETag 协商返回，release 模式从二进制读取 |
| KV 存储 | `redb` | 4.2 | 纯 Rust、单文件、ACID、mmap 存取，内存占用由页缓存天然受限；不启用 `chrono`/`uuid` 可选 feature（时间戳用 `std::time` 秒级整数，ID 用 `uuid` 自己的依赖） |
| 密码哈希 | `argon2` | 0.5 | 默认 feature（含 `password-hash`），PHC 字符串格式存储，自校验参数无需迁移逻辑 |
| JSON | `serde` + `serde_json` | 1.0 / 1.0 | serde `derive`；redb 中所有结构体存 JSON 字符串（数据量小，避免引入 bincode 二进制格式耦合 schema） |
| 日志 | `tracing` + `tracing-subscriber` | 0.1 / 0.3 | subscriber 用 `default-features = false, features = ["fmt", "env-filter"]`，禁用 `ansi`（Windows 终端兼容问题）与 `tracing-log`；v0.1 输出到 stdout，日志文件导出留到 v0.5 |
| 系统信息 | `sysinfo` | 0.37 | `default-features = false`，仅 `system`（CPU/内存）+ `disk`（磁盘列表/容量）feature，**不启用** `network`/`component`/`process` 等 |
| ID 生成 | `uuid` | 1.x | `default-features = false, features = ["v4"]`（会话 token、分享 token、存储目录 ID） |
| WebDAV 辅助 | `httpdate`、`percent-encoding` | 1 / 2 | HTTP 日期头与 URL 编解码 |
| 大文件传输 | 不引入 `memmap2`（v0.1） | — | v0.1 下载/上传用 `tokio::fs::File` + 64KB 固定 chunk 异步流式拷贝，常驻内存为零；mmap 的收益（随机读播放进度拖拽）属于 v1.0 影视模块场景，届时再引入 |

**明确不引入**：`tower-http`、`dav-server`（理由见 1.3）、`anyhow`/`thiserror`（自写 ~80 行轻量错误类型，见 §7）、数据库、Node 工具链、`image`/`kamadak-exif`（媒体模块，v0.5）。

### 1.3 WebDAV 实现方式：**自实现 handler（已决策）**

**结论：不用 `dav-server` crate，在 axum 上自实现 WebDAV 方法子集。**

权衡分析：

| 维度 | dav-server crate | axum 自实现 |
| --- | --- | --- |
| hyper 版本 | dav-server 依赖 **hyper 0.14**（旧版），axum 0.8 依赖 hyper 1.x → 二进制内同时存在两套 hyper + 两套 http 类型系统，二进制体积与常驻内存双双增加 | 单一 hyper 1.x，与 axum 同栈 |
| 集成方式 | `DavHandler` 是独立 Service，需 hyper-util 适配层桥接进 axum router，请求/响应类型反复转换 | 原生 `MethodRouter`，直接挂到 `/dav` 前缀 |
| 依赖面 | 拖入 `url`、`regex`、`lazy_static`、`percent-encoding`、`httpdate`、`uuid`、`xmltree`/`quick-xml` 等一串传递依赖 | 仅需 `httpdate` + `percent-encoding` + 手写少量 XML 模板（PROPFIND 响应用 askama/拼接生成，约 100 行） |
| 协议覆盖 | 完整 Class 1/2，RFC 4918 全量 | 只实现所需子集：`OPTIONS, PROPFIND, GET, HEAD, PUT, DELETE, MKCOL, COPY, MOVE, LOCK(独占锁, 内存态), UNLOCK`——这是 RaiDrive、Raidrive/Windows 映射、macOS Finder、Cyberduck、ES 文件浏览器等主流客户端的实际上限 |
| 内存可控性 | 后端抽象层（DavFileSystem）与我们的 FileService 之间必然产生一层中间对象 | 直接复用 FileService，零额外抽象对象 |
| 工程量 | 小 | 中等（约 600–800 行，集中在 `webdav.rs` 一个文件） |

v0.1 的 WebDAV 目标是"跨平台远程文件访问 + 主流客户端可挂载"，不需要 Class 2 完整加锁语义——只需返回一个合法的 `<D:lockdiscovery/>` 空响应 + 内存态锁表即可满足客户端探测。自实现成本一次性、收益（体积/内存/单栈纯净度）长期，**决策：自实现**。若后续测试中出现长尾客户端兼容问题，再评估引入 dav-server 作为降级预案（登记为待明确事项风险，见 §8）。

### 1.4 总体架构

```
┌────────────────────────────────────────────────────────────┐
│                    vhnas (bin crate)                       │
│  axum Router                                               │
│  ├─ /            Web 管理页面（askama + rust-embed 静态）  │
│  ├─ /api/*       REST API（JSON，Session 认证中间件）       │
│  ├─ /dav/*       WebDAV（Basic 认证，自实现 handler）       │
│  └─ /s/*         文件分享（公开，token + 提取码）           │
└──────────────────────┬─────────────────────────────────────┘
                       │ AppState (Arc)
┌──────────────────────▼─────────────────────────────────────┐
│                 vhnas-core (lib crate)                     │
│  AuthService   StorageService   FileService   ShareService │
│  ModuleRegistry（Trait 化模块开关）  RingBuffer（监控指标）  │
│  Db（redb 封装 + schema 迁移）    PathGuard（路径安全）      │
└────────────────────────────────────────────────────────────┘
```

---

## 2. Cargo Workspace 结构与文件列表

保持 **两个 crate** 的简单分层：`vhnas-core` 为纯库（无 HTTP 依赖，可独立测试），`vhnas` 为二进制（HTTP/模板/路由）。不做更细的 crate 拆分。

```
VhNAS/
├── Cargo.toml                      # workspace 根 + release profile（lto/opt-level=z/strip）
├── rust-toolchain.toml             # 固定 stable 工具链
├── .gitignore
├── docs/
│   ├── PRD.md / PRD-review.md      # 已有
│   ├── architecture.md             # 本文档
│   ├── class-diagram.mermaid
│   └── sequence-diagram.mermaid
└── crates/
    ├── vhnas-core/                 # 核心库 crate
    │   ├── Cargo.toml
    │   └── src/
    │       ├── lib.rs              # crate 入口，模块声明与 pub use
    │       ├── error.rs            # 统一错误类型 CoreError + 错误码
    │       ├── config.rs           # Config/ServerConfig/ModulesConfig 定义与默认值
    │       ├── module.rs           # Module trait + ModuleRegistry（模块开关机制）
    │       ├── db/
    │       │   ├── mod.rs          # Db 封装：打开、写事务串行化、表句柄
    │       │   ├── schema.rs       # 全部 TableDefinition 常量 + 记录结构体 (de)serial
    │       │       └── migrate.rs  # schema_version 顺序迁移框架 + 迁移步骤表
    │       ├── model/
    │       │   ├── mod.rs
    │       │   ├── user.rs         # UserRecord、Role
    │       │   ├── session.rs      # Session（内存态）
    │       │   ├── share.rs        # ShareRecord
    │       │   └── storage.rs      # StorageRoot、DiskInfo、FileEntry
    │       ├── service/
    │       │   ├── mod.rs
    │       │   ├── auth.rs         # argon2 校验、内存态 SessionStore、登录锁定
    │       │   ├── storage_service.rs  # 存储根目录 CRUD、磁盘信息、用量统计
    │       │   ├── file_service.rs     # 列目录/读写/重命名/移动/删除→回收站/恢复
    │       │   └── share_service.rs    # 分享创建/校验/过期清理
    │       └── util/
    │       │   ├── mod.rs
    │       │   ├── path_guard.rs   # 路径归一化 + 越界防护（核心安全件）
    │       │   └── ring.rs         # 固定容量无锁环形缓冲（监控趋势数据）
    └── vhnas/                      # 主二进制 crate
        ├── Cargo.toml
        └── src/
            ├── main.rs             # 启动：初始化日志→Db→Config→服务→ModuleRegistry→serve
            ├── state.rs            # AppState（Arc 各服务的聚合）
            ├── server.rs           # Router 组装、TCP listener、优雅停机
            ├── middleware/
            │   ├── mod.rs
            │   ├── auth.rs         # Session 认证中间件（/api、/dav 分策略）
            │   └── log.rs          # 轻量请求日志（method/path/耗时/status）
            ├── routes/
            │   ├── mod.rs          # 路由表总装
            │   ├── api_auth.rs     # 登录/登出/当前用户
            │   ├── api_files.rs    # 文件列表/上传/下载/重命名/移动/删除/回收站
            │   ├── api_storage.rs  # 存储根目录/磁盘/用量
            │   ├── api_settings.rs # 服务器/模块开关配置读写
            │   ├── api_system.rs   # 系统状态/监控指标
            │   ├── api_share.rs    # 分享管理（创建/列表/删除）
            │   ├── web_share.rs    # 公开分享页与直链下载 /s/{token}
            │   ├── webdav.rs       # WebDAV 方法子集实现（含 Basic 认证）
            │   └── web_pages.rs    # 管理页面路由（登录/仪表盘/文件/设置）
            └── web/
                ├── mod.rs          # rust-embed 声明 + 静态资源 handler
                ├── templates/
                │   ├── base.html       # 布局：导航 + pico.css
                │   ├── login.html
                │   ├── dashboard.html  # 指标卡 + uplot 迷你趋势
                │   ├── files.html      # htmx 文件列表 + 操作
                │   ├── settings.html   # 服务配置 + 模块开关
                │   └── share.html      # 分享落地页（提取码）
                └── static/
                    ├── pico.min.css        # 内嵌第三方（vendored）
                    ├── htmx.min.js
                    ├── alpine.min.js
                    ├── uplot.min.js + uPlot.iife.min.css
                    └── app.js / app.css    # 少量自有逻辑
```

---

## 3. 数据结构与接口设计

### 3.1 redb 表设计

所有记录值统一为 **JSON 字符串**（`&str`），键为原生类型。表定义集中在 `db/schema.rs`：

| 表名 | 键类型 | 值类型 | 内容 | 说明 |
| --- | --- | --- | --- | --- |
| `META` | `&str` | `&str` | `schema_version` 等内部元数据 | 迁移机制的锚点 |
| `CONFIG` | `&str` | `&str` | `"server"` → ServerConfig JSON；`"modules"` → ModulesConfig JSON；`"security"` → SecurityConfig JSON | 小对象整存整取 |
| `USERS` | `u64` | `&str` | UserRecord JSON | v0.1 仅 1 行管理员；表结构按多用户设计，v1.0 直接复用 |
| `SHARES` | `&str`(token) | `&str` | ShareRecord JSON | token 为分享路径主键 |
| `RECYCLE` | `u64` | `&str` | RecycleEntry JSON（原始路径、回收时间、回收站内文件名） | 文件本体移入 `<data_dir>/trash/`，此表只存元数据 |

**Schema 版本迁移机制**（`db/migrate.rs`）：

```rust
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

/// 每个迁移步骤：从 version N-1 升到 N。v0.1 只有一项：v0 → 1 建初始表。
type Migration = (u32, fn(&Database) -> Result<(), CoreError>);
const MIGRATIONS: &[Migration] = &[/* (1, migrate_v0_to_v1) */];

pub fn run_migrations(db: &Database) -> Result<(), CoreError> {
    let current = read_meta_u32(db, "schema_version").unwrap_or(0);
    for (target, step) in MIGRATIONS {
        if *target > current {
            let wtxn = db.begin_write()?;      // 单写者，天然串行
            step_inner(wtxn, *step)?;          // 成功后写 schema_version = target
        }                                       // 失败则事务回滚，DB 保持旧版本可重试
    }
    Ok(())
}
```

要点：迁移在写事务内原子完成；新增表只需追加迁移步骤并更新 `TableDefinition` 常量；升级流程 = 打开 DB → 读版本 → 顺序执行 → 记录新版本，失败自动回滚不留半态。

### 3.2 核心类型定义

```rust
// ---- model/user.rs ----
pub enum Role { Admin, User }          // serde 序列化为 "admin"/"user"
pub struct UserRecord {
    pub id: u64,
    pub username: String,              // v0.1 固定 "admin"
    pub password_hash: String,         // argon2 PHC 字符串
    pub role: Role,
    pub created_at: u64,               // Unix 秒
}

// ---- model/session.rs（内存态，不落盘）----
pub struct Session {
    pub token: Uuid,                   // 同时作为 Cookie 值与 Bearer token
    pub user_id: u64,
    pub created_at: u64,
    pub expires_at: u64,               // created_at + 24h，滑动续期（访问刷新至 now+24h）
    pub last_seen: u64,
}
pub struct SessionStore { /* DashMap 换成 RwLock<HashMap<Uuid, Session>>，锁粒度可接受 */ }
// 上限 64 个会话，超限淘汰最旧 last_seen；后台每 5 分钟清理过期项。

// ---- model/storage.rs ----
pub struct StorageRoot { pub id: Uuid, pub label: String, pub path: PathBuf, pub readonly: bool }
pub struct DiskInfo { pub name: String, pub mount_point: String,
                      pub total_bytes: u64, pub available_bytes: u64, pub fs_type: String }
pub struct FileEntry { pub name: String, pub rel_path: String, pub is_dir: bool,
                       pub size: u64, pub modified_at: u64 }

// ---- model/share.rs ----
pub struct ShareRecord {
    pub token: String,                 // 8 位 url-safe 随机串
    pub root_id: Uuid, pub rel_path: String,   // 受限资源
    pub is_dir: bool,
    pub password_hash: Option<String>, // 提取码（argon2），None = 免码
    pub expires_at: Option<u64>,       // None = 永久
    pub created_at: u64,
}

// ---- config.rs ----
pub struct Config {
    pub server: ServerConfig { bind_addr: String /*"0.0.0.0"*/, port: u16 /*8322*/ },
    pub modules: ModulesConfig { photos: bool /*false*/, media: bool /*false*/ },
    pub security: SecurityConfig { session_timeout_secs: u64 /*86400*/,
        max_login_failures: u32 /*5*/, lockout_secs: u64 /*300*/ },
}

// ---- error.rs ----
pub enum CoreError {
    BadRequest(String),     // 400
    Unauthorized,           // 401
    Forbidden,              // 403
    NotFound,               // 404
    Conflict(String),       // 409
    Io(std::io::Error),     // 500（下载/上传中断等映射 502/500）
    Internal(String),       // 500
}

// ---- module.rs：模块开关机制（为照片/影视预留）----
pub trait Module: Send + Sync {
    fn id(&self) -> &'static str;                          // "photos" / "media"
    fn enabled(&self, cfg: &ModulesConfig) -> bool;
    fn init(&mut self, ctx: &ModuleCtx) -> Result<(), CoreError>;   // 懒初始化
    fn router(&self) -> Option<Router>;                    // 各模块自有路由，merge 进主 router
    fn spawn_tasks(&mut self, ctx: &ModuleCtx) -> Vec<JoinHandle<()>>; // 后台任务（扫描等）
    fn shutdown(&mut self);                                // 释放缓存、abort 任务
}
pub struct ModuleRegistry { modules: Vec<Box<dyn Module>> }   // disabled 模块根本不实例化
```

### 3.3 REST API 接口清单

统一响应信封：成功 `{"code":0,"data":...,"message":"ok"}`；失败 `{"code":<错误码>,"data":null,"message":"<人话>"}`，HTTP 状态与 CoreError 映射（§7）。认证方式：`Cookie: vhnas_session=<token>`（Web 端）或 `Authorization: Bearer <token>`（API 对接）。

**认证**
| 方法 | 路径 | 说明 |
| --- | --- | --- |
| POST | `/api/auth/login` | body `{username, password}`；成功 Set-Cookie + 返回 `{token, expires_at}`；连续失败 5 次锁定 5 分钟 |
| POST | `/api/auth/logout` | 销毁当前会话 |
| GET | `/api/auth/me` | 当前用户信息（无会话返回 401） |

**文件**（`path` 均为相对某存储根的相对路径，`root_id` 定位根）
| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/files?root_id=&path=` | 列目录 → `[FileEntry]` |
| GET | `/api/files/content?root_id=&path=` | 下载/预览，`Range` 支持（流式 64KB chunk） |
| PUT | `/api/files/content?root_id=&path=` | 上传（原始 body 流式落盘，不进内存） |
| POST | `/api/files/mkdir` | `{root_id, path, name}` |
| POST | `/api/files/rename` | `{root_id, path, new_name}` |
| POST | `/api/files/move` | `{root_id, src, dest_dir}` |
| DELETE | `/api/files?root_id=&path=` | 移入回收站（写 RECYCLE 表 + mv 到 trash） |
| GET | `/api/files/trash` | 回收站列表 |
| POST | `/api/files/trash/restore` | `{entry_id}` 恢复 |
| DELETE | `/api/files/trash?entry_id=` | 永久删除 |

**存储**
| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/storage/roots` | 存储根目录列表 + 各自用量（dir walk 缓存 60s） |
| POST | `/api/storage/roots` | `{path, label}` 添加（校验存在且可读写） |
| DELETE | `/api/storage/roots/{id}` | 移除（不删文件） |
| GET | `/api/storage/disks` | sysinfo 磁盘列表 → `[DiskInfo]` |
| GET | `/api/storage/usage?root_id=&path=` | 指定目录空间占用（异步 walk，限制并发） |

**服务/系统**
| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET/PUT | `/api/settings/server` | 读写 ServerConfig（改端口提示需重启生效） |
| GET/PUT | `/api/settings/modules` | 模块开关（v0.1 photos/media 均默认 false 且不可开，仅占位 UI） |
| GET | `/api/system/status` | 版本、运行时长、RSS（sysinfo）、会话数、各服务状态 |
| GET | `/api/system/metrics` | 最近 5 分钟 CPU/内存/上下行环形缓冲序列（供 uplot） |

**分享**
| 方法 | 路径 | 说明 |
| --- | --- | --- |
| POST | `/api/shares` | `{root_id, path, expires_in, password?}` → ShareRecord |
| GET | `/api/shares` | 列表 |
| DELETE | `/api/shares/{token}` | 撤销 |

**公开（免登录）**
| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/s/{token}` | 分享落地页（askama；有提取码则校验后放行） |
| POST | `/s/{token}` | 提交提取码 |
| GET | `/s/{token}/download?path=` | 直链下载（校验过期/提取码/范围） |

**WebDAV**（挂载于 `/dav`，Basic 认证 = admin + 管理员密码，路径映射到全部已启用存储根）
`OPTIONS / PROPFIND / GET / HEAD / PUT / MKCOL / DELETE / COPY / MOVE / LOCK / UNLOCK`。

### 3.4 程序调用流程（请求时序）

```
客户端
  │ ① GET /api/files?root_id=..&path=/docs
  ▼
┌─ vhnas (bin) ─────────────────────────────────────────────┐
│ axum Router                                               │
│  → middleware::log      （记录耗时，直接 next()）          │
│  → middleware::auth     （/api 前缀；提取 Cookie/Bearer）  │
│      │ SessionStore.get(token) ──过期?→ 401               │
│      │ 滑动续期 expires_at = now + 24h                     │
│      ▼ 校验通过，request.extensions 注入 AuthUser          │
│  → routes::api_files::list                                │
│      │ FileService.list(root_id, rel_path)                │
│      │   └ PathGuard.resolve(root, rel_path)              │
│      │      （归一化、拒绝 ".."、canonicalize 后校验       │
│      │        仍在 root 内 → 防符号链接逃逸）              │
│      │   └ tokio::fs::read_dir → Vec<FileEntry>           │
│      │      （只保留元数据，目录句柄即用即弃，不缓存）      │
│      ▼ Response: {"code":0,"data":[FileEntry...]}          │
└───────────────────────────────────────────────────────────┘
```

文字时序（关键链路）：

1. **启动**：`main` → tracing 初始化 → `Db::open(data_dir/vhnas.redb)` → `run_migrations` → `Config::load` → 实例化各 Service → `ModuleRegistry::new`（仅实例化 enabled 模块）→ `server::build_router` merge 各路由 → `axum::serve` + 优雅停机（ctrl_c/SIGTERM → module.shutdown → db flush）。
2. **登录**：handler → `AuthService.login(username, password)` → argon2 验证（`spawn_blocking`，避免阻塞 worker）→ 成功生成 `Session` 存内存表 → Set-Cookie。
3. **文件下载**：handler → `FileService.open_read` → 校验 PathGuard → `tokio::fs::File` → `tokio_util` 式手动 64KB chunk stream 写入 body（支持 `Range` 起点 seek），全程无全文缓冲。
4. **WebDAV PROPFIND**：`webdav::propfind` → Basic 认证 → PathGuard → FileService 列目录 → 拼装 multistatus XML（`<D:response>` 每项含 getcontentlength/getlastmodified/resourcetype）。
5. **删除**：handler → `FileService.delete` → mv 到 `trash/{uuid}_{name}` → 写 RECYCLE 表（一个 redb 写事务）。

类图与时序图的 mermaid 源码已分别落盘：`docs/class-diagram.mermaid`、`docs/sequence-diagram.mermaid`。

---

## 4. 内存优化设计要点（对应 20MB 预算）

| 项 | 措施 |
| --- | --- |
| 运行时 | tokio `worker_threads = 2`；不使用大 future 栈；`spawn_blocking` 池按默认（阻塞仅 argon2 与目录 walk，天然低频） |
| 上传/下载 | 全流式：64KB chunk，禁止 `body.bytes()`/`read_to_end`（代码评审红线，写入共享知识） |
| 监控数据 | `RingBuffer<T>` 固定 300 槽（5 分钟 × 1Hz）× 4 个指标 × 8 字节 ≈ 10KB，进程内静态上限 |
| 会话表 | 上限 64 条，结构体固定大小 |
| redb | 数据量小（KB 级），mmap 页缓存由 OS 管理；不额外做对象缓存 |
| 目录列表 | 即用即弃，不缓存 FileEntry（60s 缓存仅存用量汇总数字） |
| 静态资源 | rust-embed `compression`，gzip 后约 150KB，按 ETag 304 复用 |
| 编译 | `opt-level = "z"`, `lto = "fat"`, `codegen-units = 1`, `strip = true`, `panic = "abort"` |
| 模块 | disabled 模块零实例化（ModuleRegistry 机制） |

---

## 5. 任务列表（按实现顺序，10 项）

| # | 任务 | 涉及文件 | 依赖 |
| --- | --- | --- | --- |
| T01 | **Workspace 基础设施**：workspace 根、双 crate 骨架、release profile、tracing 初始化、统一错误类型、Config 定义与默认值、`main.rs` 最小可运行 | `Cargo.toml`(根), `rust-toolchain.toml`, `.gitignore`, `crates/vhnas-core/Cargo.toml`, `crates/vhnas/Cargo.toml`, `crates/vhnas-core/src/lib.rs`, `error.rs`, `config.rs`, `crates/vhnas/src/main.rs` | — |
| T02 | **redb 持久层 + 数据模型**：Db 封装、全部表定义、JSON 序列化约定、schema 迁移框架（v0→v1）、model 全部结构体 | `db/mod.rs`, `db/schema.rs`, `db/migrate.rs`, `model/*.rs` | T01 |
| T03 | **认证服务 + 路径安全**：argon2 哈希/校验、内存态 SessionStore（上限/过期/锁定策略）、`PathGuard`（归一化+越界防护）、`RingBuffer` 工具 | `service/auth.rs`, `util/path_guard.rs`, `util/ring.rs`, `util/mod.rs` | T02 |
| T04 | **核心服务层**：StorageService（根目录 CRUD/磁盘/用量）、FileService（列目录/流式读写/重命名/移动/回收站）、ShareService（创建/校验/过期） | `service/storage_service.rs`, `service/file_service.rs`, `service/share_service.rs`, `service/mod.rs` | T03 |
| T05 | **HTTP 服务器骨架**：AppState、Router 总装、Session 认证中间件、请求日志中间件、TCP listener + 优雅停机 | `state.rs`, `server.rs`, `middleware/*`, `routes/mod.rs` | T04 |
| T06 | **REST API handlers**：auth/files/storage/settings/system/share 全部接口 + 响应信封与错误映射 | `routes/api_*.rs` | T05 |
| T07 | **WebDAV 实现**：OPTIONS/PROPFIND/GET/HEAD/PUT/MKCOL/DELETE/COPY/MOVE/LOCK/UNLOCK + Basic 认证 + multistatus XML 生成 + Range 支持 | `routes/webdav.rs` | T06 |
| T08 | **Web 管理端**：rust-embed 接入、模板全套（登录/仪表盘/文件/设置/分享页）、vendored 静态资源（pico/htmx/alpine/uplot）、页面路由 | `web/mod.rs`, `web/templates/*`, `web/static/*`, `routes/web_pages.rs` | T06 |
| T09 | **HTTP 文件分享**：`/s/{token}` 落地页 + 提取码 + 直链下载 + 过期校验 | `routes/web_share.rs` | T08 |
| T10 | **模块机制 + 集成与优化收尾**：ModuleRegistry 接入（photos/media 占位模块注册但默认禁用）、跨平台编译验证（win/mac/linux）、内存采样与调优（对照 20MB 指标）、端到端联调清单执行 | `module.rs`（core）, `main.rs`/`server.rs`（接线）, `docs/architecture.md` 更新 | T07, T09 |

关键路径：T01 → T02 → T03 → T04 → T05 → T06 → (T07 ∥ T08) → T09 → T10。

---

## 6. 依赖包清单（crates/vhnas-core 与 crates/vhnas 合并视图）

```toml
# vhnas-core
tokio     = { version = "1.47",  default-features = false, features = ["rt-multi-thread","macros","net","fs","io-util","time","signal","sync"] }
serde     = { version = "1.0",   features = ["derive"] }
serde_json= "1.0"
redb      = "4.2"
argon2    = "0.5"
uuid      = { version = "1",     default-features = false, features = ["v4"] }
tracing   = "0.1"
sysinfo   = { version = "0.37",  default-features = false, features = ["system","disk"] }

# vhnas (bin)
axum                = { version = "0.8.9", default-features = false, features = ["http1","tokio","json","query","form"] }
tower               = "0.5"      # 仅 util（fn middleware 依赖）
askama              = { version = "0.14", features = ["with-axum"] }
rust-embed          = { version = "8.7",  features = ["compression"] }
tracing-subscriber  = { version = "0.3", default-features = false, features = ["fmt","env-filter"] }
httpdate            = "1"
percent-encoding    = "2"

# 不引入：tower-http、dav-server、memmap2（v0.1）、anyhow、thiserror
```

workspace 根 `Cargo.toml` 内 `[workspace.dependencies]` 统一版本，`[profile.release]`：`opt-level="z"`, `lto="fat"`, `codegen-units=1`, `strip=true`, `panic="abort"`。

---

## 7. 共享知识（跨文件约定）

1. **错误处理**：core 层只返回 `CoreError`（`Result<T, CoreError>`），禁止 panic（除启动期 `expect`）。bin 层 `impl IntoResponse for CoreError` 统一映射：`BadRequest→400 / Unauthorized→401 / Forbidden→403 / NotFound→404 / Conflict→409 / Io·Internal→500`，body 为统一信封 `{code, data:null, message}`。错误码分段：1xxx 认证、2xxx 参数、3xxx 存储/文件、4xxx 服务状态、9xxx 内部错误。
2. **API 信封**：所有 `/api` 响应必须是 `{code, data, message}`；`code=0` 成功。WebDAV 与静态资源除外（遵循协议原样返回）。
3. **时间**：一律 Unix 秒（`u64`），字段名 `*_at`；不引入 chrono。
4. **路径**：跨存储层的路径一律 **相对存储根的 `String`**（`/` 分隔，绝对化为 `PathBuf` 只发生在 `PathGuard.resolve` 一处）。任何用户输入路径必须过 PathGuard，红线。
5. **IO 红线**：请求 handler 内禁止 `read_to_end`/`bytes()` 读文件体；大对象禁止 `clone` 进闭包（用 `Arc`）；所有常驻集合必须有显式上限。
6. **日志**：`tracing` 宏；模块前缀 `target = "vhnas::auth"` / `"vhnas::dav"` 等；默认级别 `info`，`RUST_LOG` 覆盖；禁止在日志中输出密码/会话 token 全文（可输出前 8 位）。
7. **命名**：crate 内模块名单数（`model`、`service`）；文件名 snake_case；类型 PascalCase；API 路径 kebab 不用、全小写复数资源（`/api/storage/roots`）。
8. **序列化**：redb 值 = serde_json 字符串；结构体字段增删必须走 schema 迁移（版本 +1），禁止无版本改结构。
9. **代码风格**：`#![forbid(unsafe_code)]`（两 crate 均加）；clippy `-D warnings`；每模块顶部 3–5 行 doc comment 说明职责。

---

## 8. 待明确事项

1. **WebDAV 客户端兼容长尾**：自实现方案覆盖主流客户端，但个别客户端（如 Windows 映射网络驱动器对 LOCK 的严格校验）需在 T07/T10 实测；若出现顽固不兼容，降级预案为引入 `dav-server`（接受双 hyper 栈的体积代价），该决策在 T10 收尾时确认。
2. **默认端口**：设计中取 8322，最终默认值待产品确认（可改配置，无架构影响）。
3. **HTTPS**：PRD 将 HTTPS 列为 v1.0，v0.1 仅 HTTP 明文（局域网场景），WebDAV Basic 认证明文传输密码的已知风险由版本规划兜底，无需 v0.1 处理。

---

## 9. 增补决议（主理人下达，v0.1 生效）

> 2026-09-06 架构评审通过后由主理人追加，与前文冲突时以本节为准；其余章节不做改动。

1. **Web-OS 桌面式 UI**（依据 PRD 4.2/4.3）：
   - CONFIG 表新增 `"desktop"` 键：`DesktopConfig { wallpaper_path: Option<String>, dock_order: Vec<String>, theme: String, dock_autohide: bool }`
   - 新增 API：
     - `GET /api/desktop/prefs` / `PUT /api/desktop/prefs`：桌面偏好读写
     - `POST /api/desktop/wallpaper?filename=`：原始 body 流式上传，仅 PNG/JPEG 魔数校验，≤ 10MB，存 `<data_dir>/wallpaper/`，v0.1 不做服务端压缩
     - `GET /api/desktop/wallpaper`：返回壁纸文件
   - T08 调整为：**Web-OS 外壳**（桌面 + 毛玻璃 Dock + 顶部状态栏 + 浮动窗口管理器，原生 JS + Alpine.js）+ 三个窗口应用（仪表盘 / 文件管理 / 系统设置）；其余 Dock 图标占位，点击提示「v0.5 提供」
2. **平台策略**（依据 PRD 5.4 / 风险条目）：v0.1–v1.0 仅验证 macOS（aarch64 + x86_64-apple-darwin），T10 的「跨平台编译验证」收窄为仅 macOS；平台无关约定保留（统一 `PathBuf`、禁止硬编码路径分隔符、平台代码 `cfg` 隔离），为后续扩展留位
3. **data_dir 决策**：优先级 `--data-dir` CLI 参数 > `VHNAS_DATA` 环境变量 > 默认 `~/Library/Application Support/VhNAS`（macOS）；其他平台默认值用 `cfg` 定义但不验证
4. **默认端口定案：8322**（待明确事项 #2 就此关闭）
5. **首启引导**：首次启动自动创建管理员 `admin`（默认密码 `admin`，启动日志警告提示尽快修改）；新增 `POST /api/auth/password {old_password, new_password}` 修改密码接口（校验旧密码，argon2 重新哈希后落 USERS 表）
6. **壁纸轻量约束**：默认壁纸为内置 CSS 渐变（零文件、零内存开销）；服务端不做任何图像处理，`image` crate 仍留 v0.5

**对任务列表的影响**：T01 增加 data_dir 解析逻辑；T02 增加 `DesktopConfig` 与 CONFIG `"desktop"` 键；T03 首启自动建管理员（admin/admin + 日志警告）；T06 增加 desktop 三接口与改密接口；T08 改为 Web-OS 外壳 + 三窗口应用；T10 平台验证范围收窄为 macOS（aarch64 / x86_64）。任务总数与依赖顺序不变。
