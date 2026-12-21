use super::*;
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::{
    System::LibraryLoader::GetModuleHandleW,
    UI::{Shell::*, WindowsAndMessaging::*},
};

static TRAY: OnceLock<Arc<Tray>> = OnceLock::new();
const CALLBACK: u32 = WM_APP + 1;
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;

#[derive(Default)]
pub(super) struct Tray {
    pub stop: AtomicBool,
    pub open: AtomicBool,
    pub quit: AtomicBool,
    pub drained: AtomicBool,
    pub power: AtomicBool,
    pub visible: AtomicBool,
    summary: Mutex<String>,
    code: Mutex<Option<(String, u64)>>,
    refresh: AtomicBool,
}

impl Tray {
    pub fn status(&self, status: &str) {
        *self.summary.lock().unwrap() = status.to_owned();
        self.refresh.store(true, Release);
    }
    pub fn pair(&self, code: String) -> io::Result<()> {
        require((10..=16).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_digit()))?;
        *self.code.lock().unwrap() = Some((code, now() + 60000));
        Ok(())
    }
    pub fn clear(&self) {
        *self.code.lock().unwrap() = None;
    }
}

fn popup(hwnd: HWND, tray: &Tray) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let status = tray.summary.lock().unwrap().replace('&', "&&");
        AppendMenuW(menu, MF_STRING | MF_DISABLED, 0, wide(status).as_ptr());
        AppendMenuW(menu, MF_STRING, 1, wide("&Open dashboard").as_ptr());
        AppendMenuW(menu, MF_STRING, 2, wide("&Stop capture").as_ptr());
        AppendMenuW(menu, MF_STRING, 3, wide("&Repair instructions").as_ptr());
        let mut point = POINT::default();
        GetCursorPos(&mut point);
        SetForegroundWindow(hwnd);
        let action = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD,
            point.x,
            point.y,
            0,
            hwnd,
            null(),
        );
        DestroyMenu(menu);
        PostMessageW(hwnd, WM_NULL, 0, 0);
        match action {
            1 => tray.open.store(true, Release),
            2 => tray.stop.store(true, Release),
            3 => {
                MessageBoxW(hwnd,wide("To recover a frozen service, ask an administrator to run the signed scripts\\windows-repair.ps1 in the installed MurmurIO directory.").as_ptr(),wide("MurmurIO repair").as_ptr(),MB_OK|MB_ICONINFORMATION);
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn window(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if let Some(tray) = TRAY.get() {
        match msg {
            CALLBACK
                if matches!(
                    l as u32,
                    WM_RBUTTONUP | WM_LBUTTONUP | WM_CONTEXTMENU | NIN_SELECT | NIN_KEYSELECT
                ) =>
            {
                popup(hwnd, tray);
                return 0;
            }
            WM_QUERYENDSESSION => return 1,
            WM_ENDSESSION if w != 0 => {
                tray.quit.store(true, Release);
                let end = now() + 1600;
                while now() < end && !tray.drained.load(Acquire) {
                    thread::sleep(TICK);
                }
                return 0;
            }
            WM_POWERBROADCAST if matches!(w, 4 | 6 | 7 | 18) => {
                tray.power.store(true, Release);
                return 1;
            }
            WM_CLOSE => {
                if unsafe { GetWindow(hwnd, GW_OWNER) }.is_null() {
                    tray.quit.store(true, Release);
                } else {
                    unsafe {
                        DestroyWindow(hwnd);
                    }
                }
                return 0;
            }
            _ => {}
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

pub(super) fn run(tray: Arc<Tray>, hostname: &str) -> io::Result<()> {
    require(TRAY.set(tray.clone()).is_ok())?;
    unsafe {
        let class = wide("MurmurIOTray");
        let instance = GetModuleHandleW(null());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(window),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(io::Error::last_os_error());
        }
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut icon = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as _,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: CALLBACK,
            hIcon: LoadIconW(null_mut(), IDI_APPLICATION),
            ..Default::default()
        };
        let taskbar = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
        let mut installed = false;
        let mut pairing: HWND = null_mut();
        let mut expiry = 0;
        while !tray.quit.load(Acquire) {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.message == taskbar {
                    installed = false;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if !installed || tray.refresh.swap(false, AcqRel) {
                let text = tray.summary.lock().unwrap();
                let tip = wide(format!("MurmurIO · {text}"));
                let n = tip.len().min(127);
                icon.szTip.fill(0);
                icon.szTip[..n].copy_from_slice(&tip[..n]);
                icon.hIcon = LoadIconW(
                    null_mut(),
                    if text.starts_with("Capture") {
                        IDI_WARNING
                    } else {
                        IDI_APPLICATION
                    },
                );
                installed =
                    Shell_NotifyIconW(if installed { NIM_MODIFY } else { NIM_ADD }, &icon) != 0;
                tray.visible.store(installed, Release);
            }
            let code = tray.code.lock().unwrap().clone();
            if !pairing.is_null()
                && (now() >= expiry || code.as_ref().is_none_or(|(_, until)| *until != expiry))
            {
                if IsWindow(pairing) != 0 {
                    DestroyWindow(pairing);
                }
                pairing = null_mut();
            }
            if let Some((code, until)) = code
                && until > now()
                && until != expiry
            {
                expiry = until;
                let target = wide(format!("https://{hostname}:47321/"));
                let opened = ShellExecuteW(
                    hwnd,
                    wide("open").as_ptr(),
                    target.as_ptr(),
                    null(),
                    null(),
                    SW_SHOWNORMAL,
                ) as isize;
                if opened > 32
                    && tray
                        .code
                        .lock()
                        .unwrap()
                        .as_ref()
                        .is_some_and(|(_, end)| *end == until)
                    && now() < until
                {
                    pairing = CreateWindowExW(
                        WS_EX_TOPMOST,
                        class.as_ptr(),
                        wide("MurmurIO pairing").as_ptr(),
                        WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_POPUP,
                        64,
                        64,
                        390,
                        140,
                        hwnd,
                        null_mut(),
                        instance,
                        null(),
                    );
                    if !pairing.is_null() {
                        let text = wide(format!(
                            "Pairing code    {code}\r\n\r\nExpires in 60 seconds"
                        ));
                        CreateWindowExW(
                            0,
                            wide("STATIC").as_ptr(),
                            text.as_ptr(),
                            WS_CHILD | WS_VISIBLE,
                            0,
                            0,
                            390,
                            140,
                            pairing,
                            null_mut(),
                            instance,
                            null(),
                        );
                    }
                }
            }
            thread::sleep(Duration::from_millis(50));
        }
        if installed {
            Shell_NotifyIconW(NIM_DELETE, &icon);
        }
        DestroyWindow(hwnd);
        Ok(())
    }
}
