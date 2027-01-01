//! 同步盘的“仅联机可用”文件：本机只有名字和大小，一读内容就会去云端下载。
//! 搜索、主页摘要这些批量读文件的地方都要先问这里，免得把整个网盘拉下来。

use std::fs::Metadata;
use std::path::Path;

/// 读内容会触发下载（OneDrive、iCloud、Dropbox 等用的云文件接口）
const RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
/// 打开就会触发下载
const RECALL_ON_OPEN: u32 = 0x0004_0000;
/// 内容不在本机（旧式的分级存储也用它）
const OFFLINE: u32 = 0x0000_1000;

fn attributes_mean_online_only(attributes: u32) -> bool {
    attributes & (RECALL_ON_DATA_ACCESS | RECALL_ON_OPEN | OFFLINE) != 0
}

/// 内容还在云端、没有下载到本机。只看文件属性，不会触发下载
pub fn is_online_only(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        attributes_mean_online_only(meta.file_attributes())
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        attributes_mean_online_only(0)
    }
}

/// 管着这个文件夹的同步盘
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloudDrive {
    OneDrive,
    ICloud,
    Dropbox,
    GoogleDrive,
    Nextcloud,
    Syncthing,
}

impl CloudDrive {
    pub fn name(self) -> &'static str {
        match self {
            Self::OneDrive => "OneDrive",
            Self::ICloud => "iCloud",
            Self::Dropbox => "Dropbox",
            Self::GoogleDrive => "Google Drive",
            Self::Nextcloud => "Nextcloud",
            Self::Syncthing => "Syncthing",
        }
    }
}

/// 按路径里的文件夹名认同步盘；认不出时为 `None`
fn drive_from_path(path: &Path) -> Option<CloudDrive> {
    path.components().find_map(|part| {
        let name = part.as_os_str().to_str()?.to_lowercase();
        // 单位账号的文件夹叫“OneDrive - 公司名”
        if name == "onedrive" || name.starts_with("onedrive - ") {
            return Some(CloudDrive::OneDrive);
        }
        match name.as_str() {
            "iclouddrive" | "icloud drive" => Some(CloudDrive::ICloud),
            "dropbox" => Some(CloudDrive::Dropbox),
            "google drive" | "googledrive" => Some(CloudDrive::GoogleDrive),
            "nextcloud" => Some(CloudDrive::Nextcloud),
            _ => None,
        }
    })
}

/// 这个工作区放在哪个同步盘里。会看一眼磁盘（同步软件留下的标记文件夹），放在后台调用
pub fn cloud_drive_for(root: &Path) -> Option<CloudDrive> {
    if let Some(drive) = drive_from_path(root) {
        return Some(drive);
    }
    for dir in root.ancestors() {
        if dir.join(".stfolder").exists() {
            return Some(CloudDrive::Syncthing);
        }
        if dir.join(".dropbox").exists() {
            return Some(CloudDrive::Dropbox);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attribute_bits() {
        // OneDrive 仅联机文件的实际属性值
        assert!(attributes_mean_online_only(5_248_544));
        // 普通文件（存档位）、已下载并固定的文件（PINNED）
        assert!(!attributes_mean_online_only(0x20));
        assert!(!attributes_mean_online_only(0x0008_0020));
    }

    #[test]
    fn drives_are_recognized_by_folder_name() {
        let drive = |p: &str| drive_from_path(&p.split('/').collect::<std::path::PathBuf>());
        assert_eq!(drive("Users/a/OneDrive/notes"), Some(CloudDrive::OneDrive));
        assert_eq!(drive("Users/a/OneDrive - Contoso/notes"), Some(CloudDrive::OneDrive));
        assert_eq!(drive("Users/a/iCloudDrive/notes"), Some(CloudDrive::ICloud));
        assert_eq!(drive("Users/a/Documents/onedrive-notes"), None);
    }

    #[test]
    fn syncthing_is_recognized_by_its_marker() {
        let dir = crate::sync::test_util::temp_dir("marker");
        std::fs::create_dir_all(dir.join("notes/sub")).unwrap();
        assert_eq!(cloud_drive_for(&dir.join("notes/sub")), None);
        std::fs::create_dir(dir.join("notes/.stfolder")).unwrap();
        assert_eq!(cloud_drive_for(&dir.join("notes/sub")), Some(CloudDrive::Syncthing));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
