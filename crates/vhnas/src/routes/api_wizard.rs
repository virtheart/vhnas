//! 初始化向导接口（v0.5 §1.6）。
//!
//! 首启检测：管理员仍为默认密码（META default_password=true）且未完成向导
//!（META wizard_done 缺失）→ needs_wizard=true。
//! 完成向导：三步结果一并提交（新密码 + 首个存储根 + 模块开关选择），
//! 服务端逐步校验；仅改密步强制。「稍后设置」= 只提交密码。

use super::api_result::{err, ok, wrap};
use crate::middleware::auth::extract_session;
use crate::state::AppState;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use axum::Json;
use serde::Deserialize;
use std::sync::Arc;
use vhnas_core::db::migrate::read_meta_u32;
use vhnas_core::service::auth::{validate_password, AuthService};
use vhnas_core::CoreError;

// bin 层不直接依赖 redb crate；Database 类型经 core 的 db_open 重导出不可行
//（core 未导出），这里通过 Db::raw() 返回的引用类型推断——需要显式类型名，
// 因此在 core 层补一个类型别名导入（见 vhnas_core::db::DatabaseAlias）。
use vhnas_core::db::DatabaseAlias;

/// 向导状态（免登录返回——首启时用户尚未设置密码）。
#[derive(serde::Serialize)]
pub struct WizardStatus {
    pub needs_wizard: bool,
    /// 当前管理员是否仍为默认密码
    pub default_password: bool,
}

/// GET /api/wizard/status（免登录，§1.6）
pub async fn status(State(state): State<Arc<AppState>>) -> Response {
    let default_password = read_meta_u32(state.db.raw(), vhnas_core::db::schema::KEY_DEFAULT_PASSWORD)
        .unwrap_or(0)
        == 1;
    let wizard_done = read_meta_u32(state.db.raw(), vhnas_core::db::schema::KEY_WIZARD_DONE)
        .unwrap_or(0)
        == 1;
    ok(serde_json::json!(WizardStatus {
        needs_wizard: default_password && !wizard_done,
        default_password,
    }))
}

#[derive(Deserialize)]
pub struct CompleteWizardBody {
    /// 第 1 步（强制）：新密码（≥ 8 位）
    pub new_password: String,
    /// 第 2 步（可跳过）：首个存储根
    #[serde(default)]
    pub storage_root: Option<WizardStorageRoot>,
    /// 第 3 步（可跳过）：模块开关选择
    #[serde(default)]
    pub modules: Option<WizardModules>,
}

#[derive(Deserialize)]
pub struct WizardStorageRoot {
    pub path: String,
    #[serde(default)]
    pub label: String,
}

#[derive(Deserialize)]
pub struct WizardModules {
    #[serde(default)]
    pub photos: bool,
    #[serde(default)]
    pub media: bool,
}

/// POST /api/wizard/complete（免登录可调用的窗口极小：仅当仍为默认密码
/// 或（防御）已有会话时允许；向导完成后拒绝重复提交）。
pub async fn complete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CompleteWizardBody>,
) -> Response {
    // 幂等保护：向导已标记完成 → 拒绝重复提交
    let wizard_done =
        read_meta_u32(state.db.raw(), vhnas_core::db::schema::KEY_WIZARD_DONE).unwrap_or(0) == 1;
    if wizard_done {
        return err(&CoreError::Conflict("初始化向导已完成，请登录后前往系统设置".into()));
    }
    // 访问控制：默认密码态（首启）免登录可提交；否则要求已登录
    let default_password =
        read_meta_u32(state.db.raw(), vhnas_core::db::schema::KEY_DEFAULT_PASSWORD)
            .unwrap_or(0)
            == 1;
    if !default_password && extract_session(&state, &headers).is_none() {
        return err(&CoreError::Unauthorized);
    }

    // ---- 第 1 步（强制）：密码 ≥8 位（Q6）----
    if let Err(e) = validate_password(&body.new_password) {
        return err(&e);
    }

    // argon2 CPU 密集 → spawn_blocking 串行完成三步（逐步校验，任一失败即整单拒绝）
    let st = state.clone();
    let body2 = body;
    let result = tokio::task::spawn_blocking(move || run_wizard(&st, &body2))
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))
        .and_then(|r| r);
    wrap(result)
}

/// 三步向导事务化执行：逐步校验 → 全部通过才落标记。
fn run_wizard(state: &AppState, body: &CompleteWizardBody) -> Result<serde_json::Value, CoreError> {
    // 第 1 步：改密（校验 + 落库 + 吊销全部会话）
    state.auth.change_password(1, "admin", &body.new_password)?;

    // 第 2 步（可选）：首个存储根（路径可读写校验在 add_root 内）
    let mut root_added = false;
    if let Some(sr) = &body.storage_root {
        let root = state.storage.add_root(&sr.path, &sr.label)?;
        tracing::info!(target: "vhnas::wizard", "向导添加存储根：{} ({})", root.label, root.path);
        root_added = true;
    }

    // 第 3 步（可选）：模块开关选择
    let mut modules_updated = false;
    if let Some(m) = &body.modules {
        // v0.5：photos 可选开启；media 仍不可开启
        if m.media {
            return Err(CoreError::BadRequest("影视模块暂未提供，无法开启".into()));
        }
        let mut full = state.config.write().unwrap_or_else(|p| p.into_inner());
        full.modules.photos = m.photos;
        full.save_modules(&state.db)?;
        modules_updated = true;
    }

    // 全部通过 → 写 META 标记：wizard_done=1、default_password=0
    write_meta_flag(state.db.raw(), vhnas_core::db::schema::KEY_WIZARD_DONE, 1)?;
    write_meta_flag(
        state.db.raw(),
        vhnas_core::db::schema::KEY_DEFAULT_PASSWORD,
        0,
    )?;
    tracing::info!(target: "vhnas::wizard", "初始化向导完成（root_added={root_added}, modules_updated={modules_updated}）");
    Ok(serde_json::json!({
        "ok": true,
        "root_added": root_added,
        "modules_updated": modules_updated,
    }))
}

/// 写 META 标记（0/1，独立写事务）。
fn write_meta_flag(db: &DatabaseAlias, key: &str, value: u32) -> Result<(), CoreError> {
    let write_txn = db
        .begin_write()
        .map_err(|e| CoreError::Internal(e.to_string()))?;
    {
        let mut table = write_txn
            .open_table(vhnas_core::db::schema::META)
            .map_err(|e| CoreError::Internal(e.to_string()))?;
        table
            .insert(key, value.to_string().as_str())
            .map_err(|e| CoreError::Internal(e.to_string()))?;
    }
    write_txn
        .commit()
        .map_err(|e| CoreError::Internal(e.to_string()))
}

/// 启动期检测（main.rs 调用）：检查 admin 是否仍为默认密码，
/// 结果写入 META default_password（§1.6：单次 argon2 校验 ≈ 50ms，可接受）。
///
/// # Errors
/// DB 读写失败时返回错误。
pub fn detect_default_password(state: &AppState) -> Result<(), CoreError> {
    let users = state.db.iter_u64_table(&vhnas_core::db::schema::USERS)?;
    let is_default = users
        .iter()
        .filter_map(|(_, raw)| serde_json::from_str::<vhnas_core::db::schema::UserRecord>(raw).ok())
        .find(|u| u.username == "admin")
        .map(|u| AuthService::verify_password("admin", &u.password_hash))
        .unwrap_or(false);
    write_meta_flag(
        state.db.raw(),
        vhnas_core::db::schema::KEY_DEFAULT_PASSWORD,
        u32::from(is_default),
    )?;
    if is_default {
        tracing::warn!(target: "vhnas::wizard",
            "检测到管理员仍为默认密码，首次登录将进入初始化向导");
    }
    Ok(())
}
