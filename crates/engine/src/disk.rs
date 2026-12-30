//! The few things that a program has to ask the system for: free space, giving back a part of a
//! file, and making sure that data really reached the disk.

use anyhow::{Context, Result, bail};
use std::fs::File;
use std::io;
use std::path::Path;

/// Space is given back in units of this size, at these places. NTFS needs 64 KiB.
pub const UNIT: u64 = 64 * 1024;

#[cfg(windows)]
pub fn read_at(f: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(f, buf, at)
}

#[cfg(unix)]
pub fn read_at(f: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(f, buf, at)
}

pub fn read_exact_at(f: &File, mut buf: &mut [u8], mut at: u64) -> io::Result<()> {
    while !buf.is_empty() {
        match read_at(f, buf, at) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                buf = &mut buf[n..];
                at += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// A file as a stream from a place on, without moving anybody else's place
pub struct From<'a> {
    pub file: &'a File,
    pub at: u64,
    pub left: u64,
}

impl io::Read for From<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(self.left.min(1 << 30) as usize);
        if n == 0 {
            return Ok(0);
        }
        let got = read_at(self.file, &mut buf[..n], self.at)?;
        self.at += got as u64;
        self.left -= got as u64;
        Ok(got)
    }
}

/// The disk as far as this program needs to know it
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Identity {
    pub volume: u64,
    pub links: u64,
}

#[cfg(windows)]
mod system {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetCompressedFileSizeW, GetDiskFreeSpaceExW, GetFileInformationByHandle};
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{FILE_ZERO_DATA_INFORMATION, FSCTL_SET_SPARSE, FSCTL_SET_ZERO_DATA};

    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtFlushBuffersFileEx(file: *mut std::ffi::c_void, flags: u32, parameters: *const std::ffi::c_void, size: u32, status: *mut [usize; 2]) -> i32;
    }

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain([0]).collect()
    }

    pub fn free_space(folder: &Path) -> io::Result<u64> {
        let mut free = 0;
        // SAFETY: the name ends with zero, the numbers that nobody wants may be null.
        let ok = unsafe { GetDiskFreeSpaceExW(wide(folder).as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(free) }
    }

    pub fn used_by(file: &Path) -> io::Result<u64> {
        let mut high = 0;
        // SAFETY: the name ends with zero.
        let low = unsafe { GetCompressedFileSizeW(wide(file).as_ptr(), &mut high) };
        if low == u32::MAX {
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(0) {
                return Err(e);
            }
        }
        Ok(u64::from(high) << 32 | u64::from(low))
    }

    pub fn identity(f: &File) -> io::Result<Identity> {
        // SAFETY: plain numbers, for which zero is a value.
        let mut i: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the handle is open, `i` has the right type.
        if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut i) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Identity { volume: i.dwVolumeSerialNumber.into(), links: i.nNumberOfLinks.into() })
    }

    pub fn open_folder(p: &Path) -> io::Result<File> {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        std::fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(p)
    }

    fn control<T>(f: &File, code: u32, input: Option<&T>) -> io::Result<()> {
        let (at, n) = input.map_or((std::ptr::null(), 0), |i| (std::ptr::from_ref(i).cast(), size_of::<T>() as u32));
        let mut returned = 0;
        // SAFETY: the input is as long as it is said, there is no output.
        let ok = unsafe { DeviceIoControl(f.as_raw_handle(), code, at, n, std::ptr::null_mut(), 0, &mut returned, std::ptr::null_mut()) };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    pub fn prepare(f: &File) -> io::Result<()> {
        control::<()>(f, FSCTL_SET_SPARSE, None)
    }

    pub fn punch(f: &File, from: u64, to: u64) -> io::Result<()> {
        control(f, FSCTL_SET_ZERO_DATA, Some(&FILE_ZERO_DATA_INFORMATION { FileOffset: from as i64, BeyondFinalZero: to as i64 }))
    }

    /// Sends data and description of a file to the disk, but does not make the disk empty its own
    /// memory. `settle` does that once for many files.
    pub fn push(f: &File) -> io::Result<()> {
        const NO_SYNC: u32 = 2;
        let mut status = [0usize; 2];
        // SAFETY: the handle is open for writing, `status` has the size of an IO_STATUS_BLOCK.
        let r = unsafe { NtFlushBuffersFileEx(f.as_raw_handle(), NO_SYNC, std::ptr::null(), 0, &mut status) };
        if r >= 0 { Ok(()) } else { f.sync_all() }
    }

    pub fn settle(journal: &File, _folder: &File) -> io::Result<()> {
        journal.sync_all()
    }
}

#[cfg(unix)]
mod system {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;

    fn check(r: libc::c_int) -> io::Result<()> {
        if r == -1 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    // The types of these numbers differ between systems.
    #[allow(clippy::unnecessary_cast)]
    pub fn free_space(folder: &Path) -> io::Result<u64> {
        let name = std::ffi::CString::new(folder.as_os_str().as_bytes())?;
        // SAFETY: plain numbers, for which zero is a value.
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: the name ends with zero, `s` has the right type.
        check(unsafe { libc::statvfs(name.as_ptr(), &mut s) })?;
        Ok(s.f_bavail as u64 * s.f_frsize as u64)
    }

    pub fn used_by(file: &Path) -> io::Result<u64> {
        Ok(std::fs::metadata(file)?.blocks() * 512)
    }

    pub fn identity(f: &File) -> io::Result<Identity> {
        let m = f.metadata()?;
        Ok(Identity { volume: m.dev(), links: m.nlink() })
    }

    pub fn open_folder(p: &Path) -> io::Result<File> {
        File::open(p)
    }

    pub fn prepare(_: &File) -> io::Result<()> {
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub fn punch(f: &File, from: u64, to: u64) -> io::Result<()> {
        let how = libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE;
        // SAFETY: no memory is involved.
        check(unsafe { libc::fallocate(f.as_raw_fd(), how, from as libc::off_t, (to - from) as libc::off_t) })
    }

    #[cfg(target_os = "macos")]
    pub fn punch(f: &File, from: u64, to: u64) -> io::Result<()> {
        let hole = libc::fpunchhole_t { fp_flags: 0, reserved: 0, fp_offset: from as libc::off_t, fp_length: (to - from) as libc::off_t };
        // SAFETY: `hole` has the type that this call reads.
        check(unsafe { libc::fcntl(f.as_raw_fd(), libc::F_PUNCHHOLE, &hole) })
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub fn punch(_: &File, _: u64, _: u64) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    #[cfg(target_os = "linux")]
    pub fn push(_: &File) -> io::Result<()> {
        // `settle` takes the whole file system at once.
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    pub fn push(f: &File) -> io::Result<()> {
        // SAFETY: no memory is involved.
        check(unsafe { libc::fsync(f.as_raw_fd()) })
    }

    pub fn settle(journal: &File, folder: &File) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        // SAFETY: no memory is involved.
        check(unsafe { libc::syncfs(folder.as_raw_fd()) })?;
        let _ = folder;
        journal.sync_all()
    }
}

pub use system::{free_space, identity, open_folder, push, settle, used_by};

/// Virus scanners hold a file for a moment after a program ended. That is worth some patience.
pub fn patiently<T>(mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..100 {
        match f() {
            // In use, locked, or open in memory
            Err(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33 | 1224)) => std::thread::sleep(std::time::Duration::from_millis(50)),
            r => return r,
        }
    }
    f()
}

/// Tries on a small file next to the archive whether this disk can give back parts of a file.
pub fn can_free_parts(folder: &Path) -> Result<bool> {
    let path = folder.join(format!(".zipwright-try-{}", std::process::id()));
    let made = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path);
    let mut f = made.with_context(|| format!("Cannot write in {}", folder.display()))?;
    let tried = (|| -> io::Result<bool> {
        // Not zeros, so that nothing is clever about them
        let data = vec![0xa5u8; UNIT as usize * 8];
        io::Write::write_all(&mut f, &data)?;
        f.sync_all()?;
        let before = used_by(&path)?;
        system::prepare(&f)?;
        system::punch(&f, UNIT, UNIT * 7)?;
        f.sync_all()?;
        Ok(used_by(&path)? + UNIT * 4 <= before)
    })();
    drop(f);
    let _ = std::fs::remove_file(&path);
    Ok(tried.unwrap_or(false))
}

/// Gives back an archive from any side and in any order.
pub struct Eater {
    file: File,
    /// Parts that are not needed any more, apart from each other and in order
    gone: std::collections::BTreeMap<u64, u64>,
}

impl Eater {
    pub fn new(file: File) -> Result<Self> {
        system::prepare(&file).context("This disk cannot free parts of a file")?;
        Ok(Self { file, gone: Default::default() })
    }

    /// Marks a part as not needed. Only for the notes, nothing happens on the disk.
    fn note(&mut self, mut from: u64, mut to: u64) -> (u64, u64) {
        while let Some((&a, &b)) = self.gone.range(..=to).next_back() {
            if b < from {
                break;
            }
            from = from.min(a);
            to = to.max(b);
            self.gone.remove(&a);
        }
        self.gone.insert(from, to);
        (from, to)
    }

    /// Frees a part. A unit goes when all of it is not needed any more, so nothing around it is touched.
    pub fn eat(&mut self, from: u64, to: u64) -> Result<()> {
        if from >= to {
            return Ok(());
        }
        let (a, b) = self.note(from, to);
        let start = a.next_multiple_of(UNIT).max(from / UNIT * UNIT);
        let end = (b / UNIT * UNIT).min(to.next_multiple_of(UNIT));
        if start < end
            && let Err(e) = system::punch(&self.file, start, end)
        {
            bail!("The disk did not free a part of the archive: {e}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eats_only_what_it_may() {
        let dir = tempfile::tempdir().unwrap();
        if !can_free_parts(dir.path()).unwrap() {
            eprintln!("this disk cannot free parts of a file");
            return;
        }
        let path = dir.path().join("a");
        let n = UNIT * 40;
        std::fs::write(&path, vec![7u8; n as usize]).unwrap();
        let f = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        let before = used_by(&path).unwrap();
        // As with a real archive, everything is on the disk before it starts.
        f.sync_all().unwrap();
        let mut e = Eater::new(f).unwrap();
        // Small parts in a mixed order. The last 1000 bytes and one in the middle stay.
        let step = 10_007;
        let mut parts: Vec<u64> = (0..(n - 1000) / step).collect();
        let k = parts.len();
        for i in 0..k {
            parts.swap(i, (i * 7919 + 13) % k);
        }
        let keep = parts.iter().position(|&p| p == 100).unwrap();
        parts.remove(keep);
        for p in parts {
            e.eat(p * step, (p + 1) * step).unwrap();
        }
        let left = std::fs::read(&path).unwrap();
        assert_eq!(left.len() as u64, n);
        assert!(left[100 * step as usize..101 * step as usize].iter().all(|&b| b == 7));
        assert!(left[left.len() - 1000..].iter().all(|&b| b == 7));
        e.file.sync_all().unwrap();
        // The disk may take a moment to count again.
        let mut after = used_by(&path).unwrap();
        for _ in 0..50 {
            if after > UNIT * 5 {
                std::thread::sleep(std::time::Duration::from_millis(100));
                after = used_by(&path).unwrap();
            }
        }
        assert!(after <= UNIT * 5 && before >= n, "{before} to {after}");
    }
}
