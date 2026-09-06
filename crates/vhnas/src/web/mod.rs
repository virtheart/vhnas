//! Web 模板与静态资源模块。

/// askama 模板目录（编译期查找 crates/vhnas/src/web/templates）。
#[allow(unused)]
pub const TEMPLATES_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/templates");
