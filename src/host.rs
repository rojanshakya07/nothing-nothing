//! What this PC can offer Android: memory, disk, CPU and virtualization.

use anyhow::{Result, bail};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{CloseHandle, FreeLibrary};
use windows_sys::Win32::Storage::FileSystem::{
    GetCompressedFileSizeW, GetDiskFreeSpaceExW, GetDriveTypeW,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, INFINITE, IsProcessorFeaturePresent, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

const DRIVE_FIXED: u32 = 3;
const PF_VIRT_FIRMWARE_ENABLED: u32 = 21;
const ERROR_SUCCESS_REBOOT_REQUIRED: u32 = 3010;

#[derive(Clone, Copy, Debug, Default)]
pub struct Memory {
    pub total_mb: u32,
    pub free_mb: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Virtualization {
    Ready,
    /// The CPU supports it, but the Windows feature is off.
    FeatureOff,
    /// Turned off in the PC's firmware settings.
    FirmwareOff,
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

pub fn memory() -> Memory {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `status` is a valid, correctly sized MEMORYSTATUSEX.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return Memory::default();
    }
    Memory {
        total_mb: (status.ullTotalPhys >> 20) as u32,
        free_mb: (status.ullAvailPhys >> 20) as u32,
    }
}

/// Free bytes on the drive that holds `path`, which does not have to exist yet.
pub fn free_disk_bytes(path: &Path) -> u64 {
    let Some(existing) = path.ancestors().find(|p| p.exists()) else {
        return 0;
    };
    let mut free = 0u64;
    // SAFETY: the path is NUL-terminated and `free` outlives the call.
    unsafe {
        GetDiskFreeSpaceExW(
            wide(existing).as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    free
}

/// Disk space a file really takes up, which is less than its size if it is sparse.
pub fn allocated_bytes(file: &Path) -> u64 {
    let mut high = 0u32;
    // SAFETY: the path is NUL-terminated and `high` outlives the call.
    let low = unsafe { GetCompressedFileSizeW(wide(file).as_ptr(), &mut high) };
    if low == u32::MAX && !file.exists() {
        return 0;
    }
    (u64::from(high) << 32) | u64::from(low)
}

/// The internal drive with the most free space, e.g. `D:\`.
pub fn roomiest_drive() -> PathBuf {
    ('A'..='Z')
        .map(|letter| PathBuf::from(format!("{letter}:\\")))
        // SAFETY: the path is NUL-terminated.
        .filter(|drive| unsafe { GetDriveTypeW(wide(drive).as_ptr()) } == DRIVE_FIXED)
        .max_by_key(|drive| free_disk_bytes(drive))
        .unwrap_or_else(|| PathBuf::from("C:\\"))
}

pub fn cpu_threads() -> u32 {
    std::thread::available_parallelism().map_or(4, |n| n.get() as u32)
}

pub fn virtualization() -> Virtualization {
    if hypervisor_running() {
        return Virtualization::Ready;
    }
    // SAFETY: no preconditions.
    if unsafe { IsProcessorFeaturePresent(PF_VIRT_FIRMWARE_ENABLED) } == 0 {
        Virtualization::FirmwareOff
    } else {
        Virtualization::FeatureOff
    }
}

/// Asks Windows Hypervisor Platform whether it is usable. The DLL only exists
/// once the feature is on, so it has to be looked up at run time.
fn hypervisor_running() -> bool {
    type GetCapability = unsafe extern "system" fn(i32, *mut i32, u32, *mut u32) -> i32;
    const HYPERVISOR_PRESENT: i32 = 0;

    // SAFETY: the signature matches WHvGetCapability, and the buffer is the
    // 4-byte BOOL that this capability code writes.
    unsafe {
        let dll = LoadLibraryExW(
            wide("winhvplatform.dll").as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if dll.is_null() {
            return false;
        }
        let mut present = 0i32;
        let ok = GetProcAddress(dll, c"WHvGetCapability".as_ptr().cast()).is_some_and(|f| {
            let get = std::mem::transmute::<unsafe extern "system" fn() -> isize, GetCapability>(f);
            get(HYPERVISOR_PRESENT, &mut present, 4, std::ptr::null_mut()) >= 0
        });
        FreeLibrary(dll);
        ok && present != 0
    }
}

/// Turns on Windows Hypervisor Platform. Windows shows its own admin prompt,
/// and the change takes effect after a restart. Blocks until it finishes.
pub fn enable_hypervisor() -> Result<()> {
    let system = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let file = wide(Path::new(&system).join("System32\\dism.exe"));
    let verb = wide("runas");
    let args =
        wide("/online /enable-feature /featurename:HypervisorPlatform /all /norestart /quiet");
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    // SAFETY: every string outlives the call, and the process handle is closed
    // exactly once.
    unsafe {
        if ShellExecuteExW(&mut info) == 0 || info.hProcess.is_null() {
            bail!("Windows didn't get permission to turn on virtualization.");
        }
        let mut code = 1u32;
        WaitForSingleObject(info.hProcess, INFINITE);
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hProcess);
        if code != 0 && code != ERROR_SUCCESS_REBOOT_REQUIRED {
            bail!("Windows couldn't turn on virtualization (DISM error {code}).");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_this_pc() {
        let memory = memory();
        assert!(memory.total_mb > 1024 && memory.free_mb < memory.total_mb);
        let drive = roomiest_drive();
        assert!(free_disk_bytes(&drive) > 0);
        assert!(free_disk_bytes(&drive.join("no\\such\\folder")) > 0);
        virtualization();
    }
}
