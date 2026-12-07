//! Windows evidence (`WindowsDetection`): SetupAPI devnodes including
//! nonpresent ones, published OEM INFs and their driver-store location,
//! and the current user's VineMix processes.

use std::path::Path;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_Status, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW, SetupDiGetDeviceRegistryPropertyW,
    SetupGetInfDriverStoreLocationW, CM_DEVNODE_STATUS_FLAGS, CM_PROB, CR_SUCCESS, DIGCF_ALLCLASSES, SPDRP_DRIVER, SPDRP_HARDWAREID, SP_DEVINFO_DATA,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_DATA, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND, HANDLE,
    WIN32_ERROR,
};
use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
use windows::Win32::Storage::FileSystem::{CreateFileW, GetFinalPathNameByHandleW, FILE_FLAG_BACKUP_SEMANTICS, FILE_NAME_NORMALIZED, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
use windows::Win32::System::Threading::{OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};

use crate::inf::{read_inf_text, InfIdentity};
use crate::policy::{self, ApplicationResult, DeviceEvidence, Evidence, PackageEvidence, ProcessEvidence, FAMILIES};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: owned handle.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn property(set: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO, data: &SP_DEVINFO_DATA, key: u32, succeeded: &mut bool) -> String {
    let mut required = 0u32;
    // SAFETY: size query.
    let first = unsafe { SetupDiGetDeviceRegistryPropertyW(set, data, windows::Win32::Devices::DeviceAndDriverInstallation::SETUP_DI_REGISTRY_PROPERTY(key), None, None, Some(&mut required)) };
    // The reason comes from the returned error: the thread's last-error
    // value can have been replaced by the time it is looked at.
    let failed_with = |code: WIN32_ERROR| first.as_ref().is_err_and(|error| error.code() == code.to_hresult());
    if first.is_ok() || required == 0 {
        // Only "no such property" is an ordinary empty answer.
        if !failed_with(ERROR_INVALID_DATA) {
            *succeeded = false;
        }
        return String::new();
    }
    if !failed_with(ERROR_INSUFFICIENT_BUFFER) || required > 1024 * 1024 {
        *succeeded = false;
        return String::new();
    }
    let mut bytes = vec![0u8; required as usize];
    // SAFETY: buffer sized as reported.
    if unsafe { SetupDiGetDeviceRegistryPropertyW(set, data, windows::Win32::Devices::DeviceAndDriverInstallation::SETUP_DI_REGISTRY_PROPERTY(key), None, Some(&mut bytes), None) }.is_err() {
        *succeeded = false;
        return String::new();
    }
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16_lossy(&units)
}

fn driver_version(registry_path: &str) -> String {
    let key = wide(&format!("SYSTEM\\CurrentControlSet\\Control\\Class\\{registry_path}"));
    let name = wide("DriverVersion");
    let mut buffer = vec![0u16; 512];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: valid strings and buffer.
    let status = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr()), RRF_RT_REG_SZ, None, Some(buffer.as_mut_ptr().cast()), Some(&mut size)) };
    if status.is_err() {
        return String::new();
    }
    let length = buffer.iter().position(|&u| u == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..length])
}

/// Every devnode with a VB-CABLE or VAC hardware ID, present or not.
pub fn read_devices() -> Evidence<DeviceEvidence> {
    let mut items = Vec::new();
    // SAFETY: all-class enumeration; destroyed below.
    let Ok(set) = (unsafe { SetupDiGetClassDevsW(None, PCWSTR::null(), None, DIGCF_ALLCLASSES) }) else { return Evidence { items, succeeded: false } };
    let mut succeeded = true;
    for index in 0u32.. {
        let mut data = SP_DEVINFO_DATA { cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
        // SAFETY: valid set and structure.
        if let Err(error) = unsafe { SetupDiEnumDeviceInfo(set, index, &mut data) } {
            if error.code() != ERROR_NO_MORE_ITEMS.to_hresult() {
                succeeded = false;
            }
            break;
        }
        let ids: Vec<String> = property(set, &data, SPDRP_HARDWAREID.0, &mut succeeded).split('\0').filter(|s| !s.is_empty()).map(str::to_owned).collect();
        if !FAMILIES.iter().any(|&family| ids.iter().any(|id| policy::matches_hardware_id(id, family))) {
            continue;
        }
        let registry_path = property(set, &data, SPDRP_DRIVER.0, &mut succeeded).trim_end_matches('\0').to_owned();
        let version = driver_version(&registry_path);
        let (mut status, mut problem) = (CM_DEVNODE_STATUS_FLAGS(0), CM_PROB(0));
        // SAFETY: valid devnode and out pointers.
        let result = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, data.DevInst, 0) };
        let state = if result != CR_SUCCESS {
            "DeviceUnavailable"
        } else if problem.0 == 22 {
            "DeviceDisabled"
        } else if problem.0 != 0 {
            "DeviceNeedsAttention"
        } else if status.0 & 8 != 0 {
            "DevicePresent"
        } else {
            "DeviceUnavailable"
        };
        items.push(DeviceEvidence { hardware_ids: ids, version, state: state.into() });
    }
    // SAFETY: created above.
    unsafe {
        let _ = SetupDiDestroyDeviceInfoList(set);
    }
    Evidence { items, succeeded }
}

/// Far above any real INF (the largest display-driver packages are a few
/// megabytes); a larger file is unread evidence, not a reason to load it.
const MAXIMUM_INF_BYTES: u64 = 32 * 1024 * 1024;

fn read_capped(path: &Path, maximum: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.take(maximum + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= maximum).then_some(bytes)
}

/// Published `oem*.inf` packages that declare a supported hardware ID.
pub fn read_packages() -> Evidence<PackageEvidence> {
    // Asked of Windows itself: `SystemRoot` and `windir` are whatever the
    // caller's environment says, and a guess could read an empty folder as
    // "no driver installed".
    let Some(windows) = known_folder(&windows::Win32::UI::Shell::FOLDERID_Windows).filter(|path| !path.is_empty()) else {
        return Evidence { items: Vec::new(), succeeded: false };
    };
    read_packages_in(&Path::new(&windows).join("INF"), MAXIMUM_INF_BYTES)
}

fn read_packages_in(directory: &Path, maximum: u64) -> Evidence<PackageEvidence> {
    let mut items = Vec::new();
    let mut succeeded = true;
    let Ok(entries) = std::fs::read_dir(directory) else { return Evidence { items, succeeded: false } };
    for entry in entries {
        let Ok(entry) = entry else {
            succeeded = false;
            continue;
        };
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if !(name.starts_with("oem") && name.ends_with(".inf")) {
            continue;
        }
        let path = entry.path();
        let Some(bytes) = read_capped(&path, maximum) else {
            succeeded = false;
            continue;
        };
        let inf = InfIdentity::parse(&read_inf_text(&bytes));
        for family in FAMILIES {
            if !inf.identifies(family) {
                continue;
            }
            let file = wide(&path.to_string_lossy());
            let mut location = vec![0u16; 32768];
            // SAFETY: valid path and buffer.
            let staged = unsafe { SetupGetInfDriverStoreLocationW(PCWSTR(file.as_ptr()), None, PCWSTR::null(), &mut location, None) }.is_ok();
            items.push(PackageEvidence { family, version: inf.version(), in_driver_store: staged });
        }
    }
    Evidence { items, succeeded }
}

/// The file or one of its folders is not there, as opposed to unreadable.
fn is_missing(error: &windows::core::Error) -> bool {
    [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND].iter().any(|code| error.code() == code.to_hresult())
}

fn resolve_existing(path: &str) -> (Option<String>, bool) {
    let name = wide(path);
    // SAFETY: valid path; attribute-only open.
    let handle = unsafe { CreateFileW(PCWSTR(name.as_ptr()), 0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, None) };
    let handle = match handle {
        Ok(handle) => Handle(handle),
        Err(error) => return (None, is_missing(&error)),
    };
    let mut buffer = vec![0u16; 32768];
    // SAFETY: valid handle and buffer.
    let length = unsafe { GetFinalPathNameByHandleW(handle.0, &mut buffer, FILE_NAME_NORMALIZED) } as usize;
    if length == 0 || length >= buffer.len() {
        return (None, false);
    }
    (Some(policy::normalize_final_path(&String::from_utf16_lossy(&buffer[..length]))), false)
}

/// Resolves existing link components; a new folder may have a missing suffix.
pub fn resolve_destination(path: &str) -> Option<String> {
    let mut current = policy::trim_trailing_separator(&std::path::absolute(path).ok()?.to_string_lossy()).to_owned();
    let mut suffix: Vec<String> = Vec::new();
    loop {
        let (resolved, missing) = resolve_existing(&current);
        if let Some(mut resolved) = resolved {
            while let Some(part) = suffix.pop() {
                resolved = Path::new(&resolved).join(part).to_string_lossy().into_owned();
            }
            return Some(resolved);
        }
        if !missing {
            return None;
        }
        let parent = Path::new(&current).parent()?.to_string_lossy().into_owned();
        if parent.eq_ignore_ascii_case(&current) || parent.is_empty() {
            return None;
        }
        suffix.push(Path::new(&current).file_name()?.to_string_lossy().into_owned());
        current = parent;
    }
}

fn known_folder(id: &windows::core::GUID) -> Option<String> {
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    // SAFETY: valid folder id; the string is freed with CoTaskMemFree.
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let text = path.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(path.0 as *const _));
        text
    }
}

fn is_safe_destination(directory: Option<&str>) -> bool {
    use windows::Win32::UI::Shell::{FOLDERID_Documents, FOLDERID_LocalAppData, FOLDERID_Profile, FOLDERID_System, FOLDERID_Windows};
    let Some(directory) = directory else { return false };
    let named = |id: &windows::core::GUID| known_folder(id).filter(|path| !path.is_empty());
    let resolved = |id: &windows::core::GUID| named(id).and_then(|path| resolve_destination(&path));
    let local = named(&FOLDERID_LocalAppData);
    let data = |name: &str| local.as_ref().and_then(|local| resolve_destination(&Path::new(local).join(name).to_string_lossy()));
    let folders = policy::ProtectedFolders {
        data: vec![data("AudioMixer"), data("VineMix")],
        personal: vec![resolved(&FOLDERID_Profile), resolved(&FOLDERID_LocalAppData), resolved(&FOLDERID_Documents)],
        system: vec![resolved(&FOLDERID_Windows), resolved(&FOLDERID_System)],
    };
    policy::is_safe_destination(directory, &folders)
}

/// The `TOKEN_USER` at the start of what `GetTokenInformation` wrote, when
/// it wrote a whole one.
fn token_user(buffer: &[u8], written: u32) -> Option<TOKEN_USER> {
    let written = written as usize;
    // SAFETY: a whole TOKEN_USER lies inside the buffer.
    (written >= std::mem::size_of::<TOKEN_USER>() && written <= buffer.len()).then(|| unsafe { std::ptr::read_unaligned(buffer.as_ptr().cast::<TOKEN_USER>()) })
}

fn process_user(process: HANDLE) -> Option<String> {
    let mut token = HANDLE::default();
    // SAFETY: valid process handle.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.ok()?;
    let token = Handle(token);
    let mut required = 0u32;
    // SAFETY: size query.
    let _ = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut required) };
    if required == 0 || required > 1024 * 1024 {
        return None;
    }
    let mut buffer = vec![0u8; required as usize];
    let mut written = 0u32;
    // SAFETY: buffer sized as reported.
    unsafe { GetTokenInformation(token.0, TokenUser, Some(buffer.as_mut_ptr().cast()), required, &mut written) }.ok()?;
    let user = token_user(&buffer, written)?;
    let mut text = PWSTR::null();
    // SAFETY: valid SID; freed with LocalFree.
    unsafe {
        windows::Win32::Security::Authorization::ConvertSidToStringSidW(user.User.Sid, &mut text).ok()?;
        let value = text.to_string().ok();
        let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(text.0.cast())));
        value
    }
}

fn processes_named(names: &[&str]) -> Result<Vec<u32>, ()> {
    // SAFETY: snapshot owned below.
    let snapshot = Handle(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.map_err(|_| ())?);
    collect_processes(names, |first, entry| {
        // SAFETY: the snapshot and initialized entry remain valid for both queries.
        unsafe { if first { Process32FirstW(snapshot.0, entry) } else { Process32NextW(snapshot.0, entry) } }
    })
}

fn collect_processes(names: &[&str], mut read: impl FnMut(bool, &mut PROCESSENTRY32W) -> windows::core::Result<()>) -> Result<Vec<u32>, ()> {
    let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut found = Vec::new();
    let mut first = true;
    loop {
        match read(first, &mut entry) {
            Ok(()) => {}
            Err(error) if error.code() == ERROR_NO_MORE_FILES.to_hresult() => return Ok(found),
            Err(_) => return Err(()),
        }
        first = false;
        let length = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..length]);
        if names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            found.push(entry.th32ProcessID);
        }
    }
}

/// `OpenProcess` on an id that no longer names a process. Any other refusal
/// leaves a process that may still be running.
fn has_exited(error: &windows::core::Error) -> bool {
    error.code() == ERROR_INVALID_PARAMETER.to_hresult()
}

/// The current user's VineMix or Audio Mixer sessions and install path safety.
pub fn read_application(install_directory: Option<&Path>) -> Result<ApplicationResult, String> {
    let mut items = Vec::new();
    let mut succeeded = true;
    let resolved = install_directory.map(|d| resolve_destination(&d.to_string_lossy()));
    if matches!(resolved, Some(None)) {
        succeeded = false;
    }
    let resolved = resolved.flatten();
    let install_path_safe = install_directory.is_none() || is_safe_destination(resolved.as_deref());
    let own = vinemix_platform::current_user_sid().map_err(|_| "Current user cannot be identified.".to_owned())?;
    match processes_named(&["VineMix.exe", "VineMix.Engine.exe", "AudioMixer.exe", "AudioMixer.Engine.exe"]) {
        Err(()) => succeeded = false,
        Ok(pids) => {
            for pid in pids {
                // SAFETY: plain open; closed by Handle.
                let handle = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
                    Ok(handle) => Handle(handle),
                    Err(error) => {
                        if !has_exited(&error) {
                            items.push(ProcessEvidence { same_user: None, path: None, still_running: true });
                        }
                        continue;
                    }
                };
                let same_user = process_user(handle.0).map(|user| user == own);
                let mut buffer = vec![0u16; 32768];
                let mut size = buffer.len() as u32;
                // SAFETY: valid handle and buffer.
                let path = unsafe { QueryFullProcessImageNameW(handle.0, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut size) }
                    .ok()
                    .and_then(|()| resolve_existing(&String::from_utf16_lossy(&buffer[..size as usize])).0);
                items.push(ProcessEvidence { same_user, path, still_running: true });
            }
        }
    }
    let mut result = policy::evaluate_processes(&items, succeeded, resolved.as_deref());
    result.install_path_safe = install_path_safe;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::ERROR_ACCESS_DENIED;

    /// N-15: `C:\` trimmed to `C:` is the current folder on that drive, so
    /// a drive root given as the destination was judged as some other folder.
    #[test]
    fn a_drive_root_resolves_to_itself() {
        let current = std::env::current_dir().unwrap();
        let root = current.ancestors().last().unwrap().to_string_lossy().into_owned();
        assert!(root.ends_with('\\'), "{root}");
        assert!(resolve_destination(&root).is_some_and(|resolved| resolved.eq_ignore_ascii_case(&root)), "{:?}", resolve_destination(&root));
        let nested = format!("{root}vinemix-missing-{}\\", std::process::id());
        assert!(resolve_destination(&nested).is_some_and(|resolved| resolved.eq_ignore_ascii_case(nested.trim_end_matches('\\'))));
    }

    /// N-16: an oversized `oem*.inf` is not loaded; it leaves the evidence
    /// incomplete, like any other INF that could not be read.
    #[test]
    fn oversized_inf_files_are_not_loaded() {
        let directory = std::env::temp_dir().join(format!("vinemix-setup-helper-inf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let inf = "[Version]\nClass=MEDIA\nProvider=\"VB-Audio Software\"\nDriverVer=10/07/2024,3.3.1.7\n[Manufacturer]\nVendor=Cable\n[Cable]\nDevice=Install,VBAudioVACWDM\n";
        std::fs::write(directory.join("oem1.inf"), inf).unwrap();
        std::fs::write(directory.join("other.inf"), vec![b' '; 4096]).unwrap();
        let complete = read_packages_in(&directory, 1024);
        assert!(complete.succeeded, "only oem*.inf files are read");
        assert_eq!(complete.items.len(), 1);
        assert_eq!(complete.items[0].version, "3.3.1.7");
        let padded = format!("{inf}{}", " ".repeat(2048));
        std::fs::write(directory.join("oem2.inf"), &padded).unwrap();
        let capped = read_packages_in(&directory, 1024);
        assert!(!capped.succeeded, "an INF over the limit is incomplete evidence");
        assert_eq!(capped.items.len(), 1, "and is not parsed");
        assert_eq!(read_capped(&directory.join("oem2.inf"), padded.len() as u64).map(|bytes| bytes.len()), Some(padded.len()));
        assert!(!read_packages_in(&directory.join("missing"), 1024).succeeded);
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// AUD-16: a failure is classified from the returned error, whatever
    /// the thread's last-error value has become since.
    #[test]
    fn failures_are_classified_from_the_returned_error() {
        let error = |code: WIN32_ERROR| windows::core::Error::from_hresult(code.to_hresult());
        for last in [windows::Win32::Foundation::ERROR_SUCCESS, ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER] {
            // SAFETY: sets this thread's last-error value only.
            unsafe { windows::Win32::Foundation::SetLastError(last) };
            assert!(is_missing(&error(ERROR_FILE_NOT_FOUND)) && is_missing(&error(ERROR_PATH_NOT_FOUND)));
            assert!(!is_missing(&error(ERROR_ACCESS_DENIED)), "an unreadable path is not a missing one");
            assert!(has_exited(&error(ERROR_INVALID_PARAMETER)));
            assert!(!has_exited(&error(ERROR_ACCESS_DENIED)), "a protected process may still be running");
        }
        let missing = std::env::temp_dir().join(format!("vinemix-missing-{}", std::process::id()));
        assert_eq!(resolve_existing(&missing.to_string_lossy()), (None, true));
    }

    /// N-29: a short answer is not read as a `TOKEN_USER`.
    #[test]
    fn a_short_token_answer_is_refused() {
        let size = std::mem::size_of::<TOKEN_USER>();
        let buffer = vec![0u8; size + 28];
        assert!(token_user(&buffer, size as u32).is_some());
        assert!(token_user(&buffer, size as u32 - 1).is_none());
        assert!(token_user(&buffer, 0).is_none());
        assert!(token_user(&buffer[..size - 1], size as u32).is_none(), "more than the buffer holds");
        // SAFETY: this process's own pseudo-handle.
        let own = process_user(unsafe { windows::Win32::System::Threading::GetCurrentProcess() });
        assert_eq!(own, vinemix_platform::current_user_sid().ok());
    }

    #[test]
    fn process_snapshot_distinguishes_end_from_truncated_enumeration() {
        for records in [0, 1] {
            for (stop, complete) in [(ERROR_NO_MORE_FILES, true), (ERROR_ACCESS_DENIED, false)] {
                let mut count = 0;
                let result = collect_processes(&["VineMix.exe"], |first, entry| {
                    assert_eq!(first, count == 0);
                    if count == records {
                        return Err(windows::core::Error::from_hresult(stop.to_hresult()));
                    }
                    count += 1;
                    entry.th32ProcessID = 41;
                    for (dest, unit) in entry.szExeFile.iter_mut().zip("VineMix.exe".encode_utf16()) {
                        *dest = unit;
                    }
                    Ok(())
                });
                if complete {
                    assert_eq!(result.unwrap(), vec![41; records]);
                } else {
                    assert!(result.is_err());
                    let outcome = policy::evaluate_processes(&[], false, None);
                    assert!(!outcome.succeeded && outcome.running_installed);
                }
            }
        }
    }
}
