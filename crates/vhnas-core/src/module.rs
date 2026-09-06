//! 模块开关机制（为照片 / 影视等模块预留）。
//!
//! 设计要点：disabled 模块根本不实例化（零内存占用）。由于 core crate
//! 不依赖 HTTP 框架，`Module` trait 不返回 axum Router，而是返回路由
//! 描述符（`RouteDesc`），实际路由由 bin 层在模块启用时注册。

use crate::config::ModulesConfig;
use crate::error::CoreError;
use std::path::PathBuf;

/// 模块路由描述（bin 层据此注册真实 axum 路由）。
#[derive(Debug, Clone, Copy)]
pub struct RouteDesc {
    /// HTTP 方法，如 "GET"
    pub method: &'static str,
    /// 路由路径，如 "/photos/list"
    pub path: &'static str,
}

/// 模块初始化上下文。
#[derive(Debug, Clone)]
pub struct ModuleCtx {
    /// 数据目录（trash / wallpaper / db 所在）
    pub data_dir: PathBuf,
}

/// 功能模块 trait。实现者必须 `Send + Sync`。
pub trait Module: Send + Sync {
    /// 模块唯一标识，如 "photos" / "media"。
    fn id(&self) -> &'static str;
    /// 人类可读名称。
    fn name(&self) -> &'static str;
    /// 根据模块开关配置判断是否启用。
    fn enabled(&self, cfg: &ModulesConfig) -> bool;
    /// 懒初始化（扫描索引、建缓存等）。
    fn init(&mut self, _ctx: &ModuleCtx) -> Result<(), CoreError> {
        Ok(())
    }
    /// 模块自有路由描述；实际注册由 bin 层完成。
    fn routes(&self) -> Vec<RouteDesc> {
        Vec::new()
    }
    /// 释放缓存、终止后台任务。
    fn shutdown(&mut self) {}
}

/// 模块注册表：只持有已启用模块的实例。
pub struct ModuleRegistry {
    modules: Vec<Box<dyn Module>>,
}

impl ModuleRegistry {
    /// 按配置构建注册表：仅实例化 `enabled()` 为真的模块。
    #[must_use]
    pub fn build(
        cfg: &ModulesConfig,
        factories: Vec<Box<dyn Fn() -> Box<dyn Module> + Send + Sync>>,
    ) -> Self {
        let mut modules: Vec<Box<dyn Module>> = Vec::new();
        for f in factories {
            let candidate = f();
            if candidate.enabled(cfg) {
                tracing::info!(
                    target: "vhnas::module",
                    id = candidate.id(),
                    "模块已启用并加载"
                );
                modules.push(candidate);
            }
        }
        Self { modules }
    }

    /// 当前已启用模块列表。
    #[must_use]
    pub fn modules(&self) -> &[Box<dyn Module>] {
        &self.modules
    }

    /// 已启用模块数量。
    #[must_use]
    pub fn len(&self) -> usize {
        self.modules.len()
    }

    /// 是否没有任何已启用模块。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.modules.is_empty()
    }

    /// 全部模块执行 `init`。
    pub fn init_all(&mut self, ctx: &ModuleCtx) -> Result<(), CoreError> {
        for m in &mut self.modules {
            m.init(ctx)?;
        }
        Ok(())
    }

    /// 优雅停机：逐模块释放资源。
    pub fn shutdown_all(&mut self) {
        for m in &mut self.modules {
            m.shutdown();
        }
    }
}
