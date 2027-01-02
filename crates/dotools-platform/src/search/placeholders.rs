use std::{
    fs::File,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
};
use windows_sys::Win32::{
    Storage::FileSystem::{
        FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FileAttributeTagInfo, GetFileInformationByHandleEx,
    },
    System::SystemServices::{
        IO_REPARSE_TAG_CLOUD, IO_REPARSE_TAG_CLOUD_MASK, IO_REPARSE_TAG_FILE_PLACEHOLDER,
        IO_REPARSE_TAG_ONEDRIVE,
    },
};

fn cloud_tag(tag: u32) -> bool {
    tag & !IO_REPARSE_TAG_CLOUD_MASK == IO_REPARSE_TAG_CLOUD
        || matches!(
            tag,
            IO_REPARSE_TAG_ONEDRIVE | IO_REPARSE_TAG_FILE_PLACEHOLDER
        )
}

/// For local file indexing only. Query the reparse point itself with no
/// data access. Unknown tags, junctions, links and unreadable nodes stay out.
pub fn is_cloud_placeholder(path: &Path) -> bool {
    let Ok(handle) = File::options()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    else {
        return false;
    };
    let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: the file is open throughout the call. The output type and buffer
    // size match FileAttributeTagInfo, and Windows does not retain this pointer.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle.as_raw_handle(),
            FileAttributeTagInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    };
    ok != 0 && cloud_tag(info.ReparseTag)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::SystemServices::{
        IO_REPARSE_TAG_CLOUD_1, IO_REPARSE_TAG_CLOUD_F, IO_REPARSE_TAG_MOUNT_POINT,
        IO_REPARSE_TAG_SYMLINK,
    };

    #[test]
    fn only_cloud_tags_can_bypass_the_reparse_filter() {
        for tag in [
            IO_REPARSE_TAG_CLOUD,
            IO_REPARSE_TAG_CLOUD_1,
            IO_REPARSE_TAG_CLOUD_F,
            IO_REPARSE_TAG_ONEDRIVE,
            IO_REPARSE_TAG_FILE_PLACEHOLDER,
        ] {
            assert!(cloud_tag(tag));
        }
        for tag in [
            0,
            IO_REPARSE_TAG_MOUNT_POINT,
            IO_REPARSE_TAG_SYMLINK,
            u32::MAX,
        ] {
            assert!(!cloud_tag(tag));
        }
        assert!(!is_cloud_placeholder(Path::new(".")));
    }
}
