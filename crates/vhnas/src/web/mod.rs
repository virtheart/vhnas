//! Web 模板与静态资源模块。

/// askama 模板目录（编译期默认查找 crates/vhnas/templates）。
#[allow(unused)]
pub const TEMPLATES_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/templates");
