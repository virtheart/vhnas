//! V01 SMB POC spike（一次性，gated by 主理人 go/no-go）。
//!
//! 目的：验证 `smb-server 0.4` 满足 VhNAS SMB 集成的 6 项判定标准
//!（docs/architecture-v0.5-increment.md §1.1）：
//!
//! 1. macOS Finder 挂载：⌘K `smb://127.0.0.1:8445/nas-share`（本进程启动后人工验证）
//! 2. 大文件连续读写：≥10GB 写入+读回，本地回环 ≥300MB/s（用 dd/mount_smbfs 或 Finder 拷贝）
//! 3. 断连恢复：kill 客户端进程后重连，服务端无残留锁、无 panic（观察日志）
//! 4. 中文/特殊字符文件名：真实测试数据 `/Users/chenchun/Movies/NAS测试数据` 只读浏览
//! 5. 内存开销：空闲 RSS 增量 ≤2MB、单客户端传输中增量 ≤8MB（vmmap 采样）
//! 6. 后端适配性：ShareBackend trait 已核对——async trait（4 方法：open/unlink/rename/
//!    capabilities），LocalFsBackend 为参考实现；对接 VhNAS FileService 需实现
//!    VhNasFsBackend，open 返回 `Box<dyn Handle>` 流式读写，无整文件缓存要求 ✅（定性）
//!
//! 运行方式：
//! ```text
//! cargo run -p poc-smb                       # 挂载只读真实测试数据（判定 4）
//! POC_SHARE_DIR=/path POC_WRITABLE=1 cargo run -p poc-smb   # 自定义可写共享（判定 1/2/3/5）
//! ```
//! 启动后：
//! - Finder ⌘K 连接 `smb://127.0.0.1:8445/nas-share`，用户 `admin` / 密码 `poc-admin-pass`
//! - `vmmap --summary <pid> | grep "Physical footprint"` 采样 RSS
//! - `mount_smbfs //admin:poc-admin-pass@127.0.0.1:8445/nas-share /tmp/smbmnt` 可用于
//!   dd 大文件读写测速（判定 2）
//!
//! 判定 6（后端适配性）为静态代码定性结论，见模块注释与 docs/smb-poc-report.md。

#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Instant;

use smb_server::{Access, LocalFsBackend, Share, SmbServer};

/// SMB 监听端口（架构定案 8445，Q5）。
const POC_PORT: u16 = 8445;
/// POC 用户名。
const POC_USER: &str = "admin";
/// POC 密码（NTLM 明文注册——smb-server 内部预计算 NT hash 后不留存明文）。
const POC_PASSWORD: &str = "poc-admin-pass";
/// 共享名（Finder 挂载路径 smb://host:8445/nas-share）。
const SHARE_NAME: &str = "nas-share";
/// 默认只读共享目录：真实测试数据（判定 4：中文/特殊字符文件名）。
const DEFAULT_SHARE_DIR: &str = "/Users/chenchun/Movies/NAS测试数据";

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let share_dir = std::env::var("POC_SHARE_DIR")
        .unwrap_or_else(|_| DEFAULT_SHARE_DIR.to_string());
    let writable = std::env::var("POC_WRITABLE").ok().is_some();

    let root = PathBuf::from(&share_dir);
    if !root.is_dir() {
        eprintln!("共享目录不存在或不是目录：{share_dir}");
        std::process::exit(1);
    }

    let started = Instant::now();
    // LocalFsBackend：smb-server 参考后端（cap-std 沙箱化单根目录）。
    // 判定 6 定性结论：ShareBackend 为 async trait（open/unlink/rename/capabilities），
    // open 返回 Box<dyn Handle> 流式句柄——VhNAS 集成时实现 VhNasFsBackend 把
    // 操作转接 FileService/PathGuard，64KB chunk 语义可在 Handle::read/write 内保证，
    // backend 层无整文件缓存要求。POC 阶段用 LocalFsBackend 直接验证协议栈。
    let mut backend = LocalFsBackend::new(&root).expect("打开共享根目录");
    if !writable {
        backend = backend.read_only();
    }

    // 公共模式与显式 user 授权互斥（BuildError::PublicMixedWithUsers）：
    // 可写共享 = 认证用户 RW；只读共享 = 认证用户 R
    let share = if writable {
        Share::new(SHARE_NAME, backend).user(POC_USER, Access::ReadWrite)
    } else {
        Share::new(SHARE_NAME, backend).user(POC_USER, Access::Read)
    };

    let addr: SocketAddr = format!("127.0.0.1:{POC_PORT}").parse().expect("地址解析");
    let server = SmbServer::builder()
        .listen(addr)
        .user(POC_USER, POC_PASSWORD)
        .share(share)
        .netbios_name("VHNAS-POC")
        // 传输块上限：与 VhNAS 64KB chunk 语义对齐的口径观察（crate 默认 1MiB）
        .max_read_size(1024 * 1024)
        .max_write_size(1024 * 1024)
        .build()
        .expect("构建 SMB server");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    println!("==============================================");
    println!(" poc-smb 已就绪（启动耗时 {:?}）", started.elapsed());
    println!(" 共享目录 : {share_dir}（{}）", if writable { "可写" } else { "只读" });
    println!(" 监听     : smb://127.0.0.1:{POC_PORT}/{SHARE_NAME}");
    println!(" 认证     : {POC_USER} / {POC_PASSWORD}");
    println!(" Finder   : ⌘K → smb://127.0.0.1:{POC_PORT}/{SHARE_NAME}");
    println!(" 测速     : mount_smbfs //admin:{POC_PASSWORD}@127.0.0.1:{POC_PORT}/{SHARE_NAME} /tmp/smbmnt");
    println!(" RSS 采样 : vmmap --summary $(pgrep poc-smb) | grep 'Physical footprint'");
    println!(" Ctrl-C 停止");
    println!("==============================================");

    rt.block_on(async move {
        let shutdown = server.shutdown_handle();
        // Ctrl-C → 优雅停机（判定 3：断连/停机无 panic）
        let ctrl_c = tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("收到 Ctrl-C，优雅停机");
            shutdown.shutdown();
        });
        let serve = server.serve();
        let result = serve.await;
        ctrl_c.abort();
        if let Err(e) = result {
            eprintln!("SMB server 错误：{e}");
            std::process::exit(1);
        }
    });
    tracing::info!("poc-smb 已退出");
}
