//! The few things that differ between operating systems. Each has one version per system;
//! building for one never touches the other's.
use std::{fs::{File, OpenOptions}, io, path::Path};

use anyhow::{Result, bail};

/// Create a file that must not exist yet, readable by its owner only.
#[cfg(unix)]
pub fn create_private(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
}

/// On Windows a file in the user's own folder is already closed to other users.
#[cfg(windows)]
pub fn create_private(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

#[cfg(unix)]
pub fn read_exact_at(file: &File, bytes: &mut [u8], at: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, bytes, at)
}

#[cfg(unix)]
pub fn write_all_at(file: &File, bytes: &[u8], at: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, bytes, at)
}

#[cfg(windows)]
pub fn read_exact_at(file: &File, mut bytes: &mut [u8], mut at: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !bytes.is_empty() {
        match file.seek_read(bytes, at)? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            n => {
                bytes = &mut bytes[n..];
                at += n as u64;
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
pub fn write_all_at(file: &File, mut bytes: &[u8], mut at: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !bytes.is_empty() {
        match file.seek_write(bytes, at)? {
            0 => return Err(io::ErrorKind::WriteZero.into()),
            n => {
                bytes = &bytes[n..];
                at += n as u64;
            }
        }
    }
    Ok(())
}

/// Bytes still free for us on the disk of this folder.
#[cfg(unix)]
pub fn free_space(folder: &Path) -> Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(folder.as_os_str().as_bytes())?;
    // SAFETY: a valid path and a zeroed structure for the answer.
    unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(path.as_ptr(), &mut stat) != 0 {
            bail!("cannot read the free space of {}", folder.display());
        }
        Ok(stat.f_bavail as u64 * stat.f_frsize as u64)
    }
}

#[cfg(windows)]
pub fn free_space(folder: &Path) -> Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(folder: *const u16, free_for_us: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    }
    let path: Vec<u16> = folder.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut ours, mut total, mut free) = (0, 0, 0);
    // SAFETY: a zero-ended path and three places for the answers.
    if unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut ours, &mut total, &mut free) } == 0 {
        bail!("cannot read the free space of {}", folder.display());
    }
    Ok(ours)
}

/// The engine's libraries, in the order they need each other.
#[cfg(not(any(windows, target_os = "macos")))]
pub const ENGINE: [&str; 6] = ["libggml-base.so", "libggml-cpu.so", "libggml.so", "libllama.so", "libllama-common.so", "libmtmd.so"];
#[cfg(target_os = "macos")]
pub const ENGINE: [&str; 8] = ["libggml-base.0.dylib", "libggml-cpu.0.dylib", "libggml-blas.0.dylib", "libggml-metal.0.dylib",
                               "libggml.0.dylib", "libllama.0.dylib", "libllama-common.0.dylib", "libmtmd.0.dylib"];
#[cfg(windows)]
pub const ENGINE: [&str; 6] = ["ggml-base.dll", "ggml-cpu.dll", "ggml.dll", "llama.dll", "llama-common.dll", "mtmd.dll"];

/// Select's bridge to the engine.
#[cfg(not(any(windows, target_os = "macos")))]
pub const EMBED: &str = "libllmms_embed.so";
#[cfg(target_os = "macos")]
pub const EMBED: &str = "libllmms_embed.dylib";
#[cfg(windows)]
pub const EMBED: &str = "llmms_embed.dll";
