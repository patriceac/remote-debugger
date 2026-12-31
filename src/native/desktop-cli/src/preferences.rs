//! The automatic WAN preference uses an empty marker in the selected profile.
//! This command never starts a listener or changes a grant.
use std::{
    fs::{self, File},
    io,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::Path,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FileDispositionInfo, SetFileInformationByHandle,
};

pub(super) fn directory(path: &Path) -> io::Result<File> {
    let handle = File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let meta = handle.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(handle)
}

pub(super) fn auto_wan(root: &Path, option: Option<&str>) -> io::Result<bool> {
    let marker = root.join("automatic-wan.disabled");
    let enable = match option {
        Some("on") => true,
        Some("off") => false,
        _ => return Ok(rd_controller::automatic_wan_enabled(root)),
    };
    if let Err(e) = fs::create_dir(root)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    let _folder = directory(root)?;
    if !enable {
        match File::create_new(&marker) {
            Ok(_) => return Ok(false),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    let file = match File::options()
        .access_mode(FILE_READ_ATTRIBUTES | if enable { DELETE } else { 0 })
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&marker)
    {
        Err(e) if enable && e.kind() == io::ErrorKind::NotFound => return Ok(true),
        result => result?,
    };
    let info = file.metadata()?;
    if !info.is_file()
        || info.len() != 0
        || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if enable {
        let removal = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: delete only the verified empty marker through its held handle.
        if unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                std::ptr::addr_of!(removal).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(enable)
}
