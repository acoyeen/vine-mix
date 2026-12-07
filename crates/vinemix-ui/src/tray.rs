//! The notification-area icon (`TrayBranding`, `App` tray menu): double-click
//! opens the window; the menu offers Open VineMix, Windows sound settings
//! and Quit VineMix. Runs on its own thread with a hidden top-level window.

use std::sync::mpsc::Sender;
use std::cell::OnceCell;
use std::sync::Arc;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconFromResourceEx, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW,
    GetCursorPos, GetMessageW, GetSystemMetrics, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    SetForegroundWindow, TrackPopupMenu, TranslateMessage, HICON, IMAGE_FLAGS, LR_DEFAULTCOLOR, MF_SEPARATOR, MF_STRING, MSG,
    SM_CXSMICON, SM_CYSMICON, TPM_BOTTOMALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_CONTEXTMENU,
    WM_DESTROY, WM_LBUTTONDBLCLK, WM_NULL, WM_RBUTTONUP, WNDCLASSW,
};

use crate::platform::wide;
use crate::ui::app::Command;

const CALLBACK: u32 = WM_APP + 1;
const ICON: &[u8] = include_bytes!("../assets/branding/tray.ico");
const TIP: &str = "VineMix";

struct Shared {
    sender: Sender<Command>,
    repaint: Arc<dyn Fn() + Send + Sync>,
    taskbar_created: u32,
    icon: isize,
}

thread_local! {
    static SHARED: OnceCell<Shared> = const { OnceCell::new() };
}

fn send(command: Command) {
    SHARED.with(|cell| {
        if let Some(shared) = cell.get() {
            let _ = shared.sender.send(command);
            (shared.repaint)();
        }
    });
}

fn add_icon(window: HWND, icon: HICON) {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: CALLBACK,
        hIcon: icon,
        ..Default::default()
    };
    for (target, source) in data.szTip.iter_mut().zip(TIP.encode_utf16()) {
        *target = source;
    }
    // SAFETY: valid structure and window.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &data);
    }
}

fn remove_icon(window: HWND) {
    let data = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: window, uID: 1, ..Default::default() };
    // SAFETY: valid structure.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &data);
    }
}

fn show_menu(window: HWND) {
    // SAFETY: menu created and destroyed here; window owned by this thread.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let items = [(1usize, "Open VineMix"), (2, "Windows sound settings")];
        for (id, label) in items {
            let text = wide(label);
            let _ = AppendMenuW(menu, MF_STRING, id, PCWSTR(text.as_ptr()));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let quit = wide("Quit VineMix");
        let _ = AppendMenuW(menu, MF_STRING, 3, PCWSTR(quit.as_ptr()));
        let mut point = Default::default();
        let _ = GetCursorPos(&mut point);
        let _ = SetForegroundWindow(window);
        let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, point.x, point.y, Some(0), window, None);
        // Without a message after it, a notification-area menu can stay
        // open when the user clicks elsewhere.
        let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        match chosen.0 {
            1 => send(Command::Show),
            2 => send(Command::SoundSettings),
            3 => send(Command::Quit),
            _ => {}
        }
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == CALLBACK {
        match (lparam.0 & 0xFFFF) as u32 {
            WM_LBUTTONDBLCLK => send(Command::Show),
            WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(window),
            _ => {}
        }
        return LRESULT(0);
    }
    let restored = SHARED.with(|cell| {
        cell.get().is_some_and(|shared| {
            if message == shared.taskbar_created && message != 0 {
                add_icon(window, HICON(shared.icon as *mut _));
                true
            } else {
                false
            }
        })
    });
    if restored { return LRESULT(0); }
    match message {
        WM_CLOSE => {
            // SAFETY: our own window.
            unsafe {
                let _ = DestroyWindow(window);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // Here rather than in WM_CLOSE: a window destroyed by any other
            // route must not leave its icon behind either.
            remove_icon(window);
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// One image in an `.ico` file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IconImage {
    width: u32,
    bits: u16,
    offset: usize,
    size: usize,
}

/// The images an `.ico` file holds, read from its directory: a 6-byte
/// header, then 16 bytes per image. Entries that point outside the file are
/// left out.
fn icon_images(file: &[u8]) -> Vec<IconImage> {
    let word = |at: usize| file.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let long = |at: usize| file.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let (Some(0), Some(1), Some(count)) = (word(0), word(2), word(4)) else { return Vec::new() };
    (0..usize::from(count))
        .filter_map(|index| {
            let entry = 6 + index * 16;
            // A stored width of 0 means 256.
            let width = match *file.get(entry)? {
                0 => 256,
                width => u32::from(width),
            };
            let (bits, size, offset) = (word(entry + 6)?, long(entry + 8)?, long(entry + 12)?);
            (size != 0 && offset.checked_add(size)? <= file.len()).then_some(IconImage { width, bits, offset, size })
        })
        .collect()
}

/// The image to show at `wanted` pixels: the smallest one at least that
/// large, so Windows never has to enlarge it, or failing that the largest;
/// the deepest colour among images of one size.
fn icon_image_for(file: &[u8], wanted: u32) -> Option<&[u8]> {
    let image = icon_images(file).into_iter().min_by_key(|image| (image.width < wanted, image.width.abs_diff(wanted), std::cmp::Reverse(image.bits)))?;
    file.get(image.offset..image.offset + image.size)
}

fn load_icon() -> HICON {
    // SAFETY: plain metric queries.
    let (cx, cy) = unsafe { (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON)) };
    // `LookupIconIdFromDirectoryEx` reads a resource directory, whose
    // entries are 14 bytes and hold resource numbers. Given this file it
    // settled on the 16-pixel image at every scale.
    let Some(image) = icon_image_for(ICON, cx.max(1) as u32) else { return HICON::default() };
    // SAFETY: `image` is exactly one image of the embedded file.
    unsafe { CreateIconFromResourceEx(image, true, 0x0003_0000, cx, cy, IMAGE_FLAGS(LR_DEFAULTCOLOR.0)) }.unwrap_or_default()
}

/// A running tray icon; dropping it removes the icon.
#[derive(Debug)]
pub struct Tray {
    window: isize,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Tray {
    pub fn start(sender: Sender<Command>, repaint: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (ready, window) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("VineMix tray".into())
            .spawn(move || {
                let class = wide("VineMix.Tray");
                let created = wide("TaskbarCreated");
                // SAFETY: registers and creates a hidden top-level window on this thread.
                unsafe {
                    let taskbar_created = RegisterWindowMessageW(PCWSTR(created.as_ptr()));
                    let wc = WNDCLASSW { lpfnWndProc: Some(procedure), lpszClassName: PCWSTR(class.as_ptr()), ..Default::default() };
                    RegisterClassW(&wc);
                    let Ok(hwnd) = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class.as_ptr()),
                        PCWSTR(class.as_ptr()),
                        WINDOW_STYLE(0),
                        0,
                        0,
                        0,
                        0,
                        None,
                        None,
                        None,
                        None,
                    ) else {
                        return;
                    };
                    let icon = load_icon();
                    SHARED.with(|cell| { let _ = cell.set(Shared { sender, repaint, taskbar_created, icon: icon.0 as isize }); });
                    let _ = ready.send(hwnd.0 as isize);
                    add_icon(hwnd, icon);
                    let mut message = MSG::default();
                    while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                    if !icon.is_invalid() {
                        let _ = DestroyIcon(icon);
                    }
                }
            })
            .ok();
        Self { window: window.recv().unwrap_or(0), thread }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        let handle = self.window;
        if handle != 0 {
            // SAFETY: posting to our own window.
            unsafe {
                let _ = PostMessageW(Some(HWND(handle as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An `.ico` file with one image per `(width, bits)`, each holding its
    /// own index as payload.
    fn ico(images: &[(u32, u16)]) -> Vec<u8> {
        let mut file = vec![0, 0, 1, 0];
        file.extend((images.len() as u16).to_le_bytes());
        let mut offset = 6 + images.len() * 16;
        for (index, (width, bits)) in images.iter().enumerate() {
            let size = 4 + index;
            file.extend([if *width == 256 { 0 } else { *width as u8 }; 2]);
            file.extend([0, 0, 1, 0]);
            file.extend(bits.to_le_bytes());
            file.extend((size as u32).to_le_bytes());
            file.extend((offset as u32).to_le_bytes());
            offset += size;
        }
        for (index, _) in images.iter().enumerate() {
            file.extend(std::iter::repeat_n(index as u8, 4 + index));
        }
        file
    }

    /// N-11: each tray scale gets its own image, exactly that image's bytes.
    #[test]
    fn the_tray_image_matches_the_small_icon_size() {
        let file = ico(&[(16, 32), (20, 32), (24, 8), (24, 32), (32, 32), (256, 32)]);
        let picked = |wanted| icon_image_for(&file, wanted).map(<[u8]>::to_vec);
        assert_eq!(picked(16), Some(vec![0; 4]));
        assert_eq!(picked(20), Some(vec![1; 5]));
        assert_eq!(picked(24), Some(vec![3; 7]), "the deeper of two 24-pixel images");
        assert_eq!(picked(32), Some(vec![4; 8]));
        assert_eq!(picked(18), Some(vec![1; 5]), "the next size up, never an enlarged smaller one");
        assert_eq!(picked(40), Some(vec![5; 9]));
        assert_eq!(picked(400), Some(vec![5; 9]), "the largest when nothing is large enough");
    }

    #[test]
    fn a_damaged_icon_directory_yields_no_out_of_range_image() {
        assert_eq!(icon_image_for(&[], 16), None);
        assert_eq!(icon_image_for(&[0, 0, 1, 0, 9, 0], 16), None, "entries missing");
        assert_eq!(icon_image_for(&[0, 0, 2, 0, 1, 0], 16), None, "a cursor file");
        let mut file = ico(&[(16, 32), (32, 32)]);
        // The 16-pixel entry now claims more bytes than the file holds.
        file[6 + 8..6 + 12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(icon_image_for(&file, 16), Some(&[1u8; 5][..]));
        file.truncate(file.len() - 1);
        assert_eq!(icon_image_for(&file, 16), None);
    }

    #[test]
    fn the_embedded_tray_icon_has_an_image_for_each_common_scale() {
        let widths: Vec<u32> = icon_images(ICON).iter().map(|image| image.width).collect();
        for wanted in [16, 20, 24, 32] {
            assert!(widths.contains(&wanted), "{wanted} px missing from {widths:?}");
            assert!(icon_image_for(ICON, wanted).is_some());
        }
    }
}
