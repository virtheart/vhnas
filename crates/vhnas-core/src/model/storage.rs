//! 存储与文件条目模型。

/// 磁盘信息（sysinfo 采集）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct DiskInfo {
    /// 挂载点
    pub mount_point: String,
    /// 总容量字节
    pub total_bytes: u64,
    /// 可用字节
    pub available_bytes: u64,
    /// 文件系统类型
    pub fs_type: String,
    /// 是否可移除介质
    pub is_removable: bool,
}

/// 文件条目（目录列表项，即用即弃不缓存）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct FileEntry {
    pub name: String,
    /// 相对存储根路径（/ 分隔）
    pub rel_path: String,
    pub is_dir: bool,
    /// 字节；目录为 0
    pub size: u64,
    /// Unix 秒
    pub modified_at: u64,
}

/// 目录用量统计结果。
#[derive(Debug, Clone, serde::Serialize)]
pub struct UsageStats {
    /// 文件数
    pub files: u64,
    /// 目录数（不含自身）
    pub dirs: u64,
    /// 总字节数
    pub total_bytes: u64,
}
