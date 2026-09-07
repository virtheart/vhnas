//! SFTP hostkey 管理（架构 §1.2 hostkey.rs）。
//!
//! 首次启动生成 Ed25519 host key 存 `<data_dir>/hostkey_ed25519`（OpenSSH PEM），
//! 后续启动加载复用；指纹（SHA256 Base64）输出到日志供客户端比对。

use crate::error::CoreError;
use std::path::Path;

/// hostkey 文件名（数据目录内）。
const HOSTKEY_FILE: &str = "hostkey_ed25519";

/// 加载或首次生成 Ed25519 host key。
///
/// # Errors
/// 文件读写失败或密钥解析失败时返回错误。
pub fn load_or_generate(data_dir: &Path) -> Result<russh::keys::PrivateKey, CoreError> {
    let path = data_dir.join(HOSTKEY_FILE);
    let key = if path.exists() {
        let pem = std::fs::read_to_string(&path)
            .map_err(|e| CoreError::Internal(format!("hostkey 读取失败：{e}")))?;
        russh::keys::PrivateKey::from_openssh(&pem)
            .map_err(|e| CoreError::Internal(format!("hostkey 解析失败：{e}")))?
    } else {
        // 首启生成（rand::rng 为 rand 0.10 API；russh 传递依赖，无新增编译单元）
        let key =
            russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519)
                .map_err(|e| CoreError::Internal(format!("hostkey 生成失败：{e}")))?;
        let pem = key
            .to_openssh(russh::keys::ssh_key::LineEnding::LF)
            .map_err(|e| CoreError::Internal(format!("hostkey 序列化失败：{e}")))?;
        std::fs::write(&path, pem.as_bytes())
            .map_err(|e| CoreError::Internal(format!("hostkey 写入失败：{e}")))?;
        // 权限收紧为 0600（owner-only；unix 语义）
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        tracing::info!(target: "vhnas::sftp", "已生成 Ed25519 hostkey：{}", path.display());
        key
    };
    tracing::info!(
        target: "vhnas::sftp",
        "SFTP hostkey 指纹：{}",
        key.public_key().fingerprint(russh::keys::HashAlg::Sha256)
    );
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_run_generates_and_second_run_loads_same_key() {
        let dir = std::env::temp_dir().join(format!("vhnas_hk_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let k1 = load_or_generate(&dir).unwrap();
        let k2 = load_or_generate(&dir).unwrap();
        // 同一文件加载：公钥一致
        assert_eq!(
            k1.public_key().to_bytes().unwrap(),
            k2.public_key().to_bytes().unwrap()
        );
        assert!(dir.join(HOSTKEY_FILE).exists());
        // 指纹稳定且为 SHA256 风格（SHA256:开头，Base64 无填充 43 字符）
        let fp1 = k1.public_key().fingerprint(russh::keys::HashAlg::Sha256).to_string();
        let fp2 = k2.public_key().fingerprint(russh::keys::HashAlg::Sha256).to_string();
        assert_eq!(fp1, fp2);
        assert!(fp1.starts_with("SHA256:"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
