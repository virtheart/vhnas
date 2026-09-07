# vendored smb-server 0.4.0 — 与上游的差异

上游：https://crates.io/crates/smb-server/0.4.0（MIT）
仓库快照：`~/.cargo/registry/src/*/smb-server-0.4.0`，原样拷贝。

## 唯一改动：`src/lib.rs` 导出面扩展

smb-server 0.4.0 将 `SmbPath`（`path.rs`）、`SmbError`/`SmbResult`（`error.rs`）、
`FileTimes`/`BackendCapabilities`（`backend.rs`）定义为 `pub` 类型，但所在模块
未 `pub`、crate root 也未 re-export。外部 crates 因此**无法写出这些类型名**，
也就无法实现 `ShareBackend` / `Handle` trait（trait 方法签名直接引用它们）。
crate 自带的 `LocalFsBackend` 等示例都在 crate 内部实现，未暴露第三方 backend
的可用路径。

补丁：在 `lib.rs` 的 `pub use` 区追加 4 行 re-export（见下方 diff），
不改任何实现代码。

```diff
 pub use backend::{DirEntry, FileInfo, Handle, OpenIntent, OpenOptions, ShareBackend};
+pub use backend::{BackendCapabilities, FileTimes};
+pub use error::{SmbError, SmbResult};
+pub use path::SmbPath;
+pub use server::ShutdownHandle;
 pub use builder::{Access, Share};
```

## 升级路径

若上游后续版本补齐导出（或提供 backend 实现文档），删除本目录、
workspace `Cargo.toml` 中的 `[patch.crates-io]` 段，恢复直接依赖 crates.io 版本。
