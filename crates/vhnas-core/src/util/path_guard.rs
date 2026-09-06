//! PathGuard：路径归一化 + 越界防护（核心安全件）。
//!
//! 红线约定：任何用户输入路径必须过 PathGuard 后才能落到真实文件系统。
//! 防护目标：`..` 穿越、绝对路径注入、符号链接逃逸。

use crate::error::CoreError;
use std::path::{Component, Path, PathBuf};

/// 相对路径校验与解析器。
pub struct PathGuard;

impl PathGuard {
    /// 校验相对路径合法性并归一化。
    ///
    /// 规则：
    /// - 必须是相对路径（拒绝 `/abs`、`C:\` 风格由平台语义天然排除）
    /// - 每段只允许 `Normal`；拒绝 `..`、`.`、根、前缀组件
    /// - 输出以 `/` 分隔的规范 rel_path（空路径 = 根目录 ""）
    pub fn normalize(rel: &str) -> Result<String, CoreError> {
        if rel.contains('\\') {
            return Err(CoreError::BadRequest("路径不允许包含反斜杠".into()));
        }
        let rel = rel.trim_start_matches('/');
        if rel.is_empty() {
            return Ok(String::new());
        }
        let path = Path::new(rel);
        let mut parts: Vec<String> = Vec::new();
        for comp in path.components() {
            match comp {
                Component::Normal(seg) => {
                    let s = seg.to_string_lossy();
                    if s == "." || s == ".." {
                        return Err(CoreError::Forbidden);
                    }
                    parts.push(s.to_string());
                }
                Component::CurDir => {
                    return Err(CoreError::BadRequest("路径不允许包含 '.'".into()));
                }
                Component::ParentDir => {
                    return Err(CoreError::Forbidden);
                }
                _ => return Err(CoreError::BadRequest("路径必须为相对路径".into())),
            }
        }
        Ok(parts.join("/"))
    }

    /// 把 rel_path 解析到 root 下的绝对路径（纯词法拼接，不做 IO）。
    #[must_use]
    pub fn resolve_lexical(root: &Path, rel: &str) -> PathBuf {
        let mut p = root.to_path_buf();
        if !rel.is_empty() {
            for seg in rel.split('/') {
                if !seg.is_empty() {
                    p.push(seg);
                }
            }
        }
        p
    }

    /// 解析并做符号链接逃逸校验：canonicalize 后必须仍在 root 内。
    ///
    /// 注意：目标不需要存在（读目录列表时允许不存在 → 由调用方处理 NotFound）。
    /// 当目标不存在时 canonicalize 失败，退化为词法校验（父目录链词法上不出 root）。
    pub fn resolve_canonical(root: &Path, rel: &str) -> Result<PathBuf, CoreError> {
        let rel = Self::normalize(rel)?;
        let full = Self::resolve_lexical(root, &rel);
        match full.canonicalize() {
            Ok(canon) => {
                let root_canon = root
                    .canonicalize()
                    .map_err(|e| CoreError::Internal(format!("存储根不可访问：{e}")))?;
                if canon.starts_with(&root_canon) {
                    Ok(canon)
                } else {
                    Err(CoreError::Forbidden)
                }
            }
            Err(_) => {
                // 目标不存在：退化为词法校验（各段已保证无 ..，直接返回词法路径）
                Ok(full)
            }
        }
    }

    /// 列目录用：目标必须存在且在 root 内（目录或文件均可）。
    pub fn resolve_existing(root: &Path, rel: &str) -> Result<PathBuf, CoreError> {
        let rel = Self::normalize(rel)?;
        let full = Self::resolve_lexical(root, &rel);
        let root_canon = root
            .canonicalize()
            .map_err(|_| CoreError::NotFound)?;
        if !full.exists() {
            return Err(CoreError::NotFound);
        }
        let canon = full
            .canonicalize()
            .map_err(|_| CoreError::NotFound)?;
        if canon.starts_with(&root_canon) {
            Ok(canon)
        } else {
            Err(CoreError::Forbidden)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_rejects_traversal() {
        assert!(PathGuard::normalize("../etc/passwd").is_err());
        assert!(PathGuard::normalize("a/../../b").is_err());
        assert!(PathGuard::normalize("a/../b").is_err());
        assert!(PathGuard::normalize("/abs/path").is_ok()); // 前导 / 被容忍并剥离
        assert!(PathGuard::normalize("a\\b").is_err());
    }

    #[test]
    fn normalize_ok() {
        assert_eq!(PathGuard::normalize("").unwrap(), "");
        assert_eq!(PathGuard::normalize("/").unwrap(), "");
        assert_eq!(PathGuard::normalize("docs/notes.md").unwrap(), "docs/notes.md");
        assert_eq!(PathGuard::normalize("///a//b///").unwrap(), "a/b");
    }

    #[test]
    fn resolve_lexical_joins() {
        let root = Path::new("/data/root");
        assert_eq!(
            PathGuard::resolve_lexical(root, "a/b"),
            PathBuf::from("/data/root/a/b")
        );
        assert_eq!(PathGuard::resolve_lexical(root, ""), PathBuf::from("/data/root"));
    }

    #[test]
    fn canonical_blocks_symlink_escape() {
        let dir = std::env::temp_dir().join(format!("vhnas_pg_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("root");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), b"x").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("leak.txt")).unwrap();
            assert!(matches!(
                PathGuard::resolve_existing(&root, "leak.txt"),
                Err(CoreError::Forbidden)
            ));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn canonical_allows_normal() {
        let dir = std::env::temp_dir().join(format!("vhnas_pg2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("ok.txt"), b"hi").unwrap();
        let got = PathGuard::resolve_existing(&root, "ok.txt").unwrap();
        assert!(got.ends_with("ok.txt"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
