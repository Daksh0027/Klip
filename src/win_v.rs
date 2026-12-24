//! Opt-in interception of the exact Win+V shortcut on the current desktop.
use std::{cell::Cell, io, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

pub const OPEN: u32 = WM_APP + 17;
#[cfg(test)]
const TEST_KEY: usize = 0x4b4c4950;

thread_local! {
    static WINDOW: Cell<HWND> = const { Cell::new(null_mut()) };
    static SUPPRESS_V: Cell<bool> = const { Cell::new(false) };
}

pub struct WinV(HHOOK);

impl WinV {
    pub fn install(window: HWND) -> io::Result<Self> {
        let hook = unsafe {
            SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(keyboard),
                GetModuleHandleW(null_mut()),
                0,
            )
        };
        if hook.is_null() {
            return Err(io::Error::last_os_error());
        }
        WINDOW.set(window);
        Ok(Self(hook))
    }
}

impl Drop for WinV {
    fn drop(&mut self) {
        unsafe {
            UnhookWindowsHookEx(self.0);
        }
        WINDOW.set(null_mut());
        SUPPRESS_V.set(false);
    }
}

unsafe extern "system" fn keyboard(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32 {
            let key = &*(data as *const KBDLLHOOKSTRUCT);
            let physical = key.flags & LLKHF_INJECTED == 0;
            #[cfg(test)]
            let physical = physical || key.dwExtraInfo == TEST_KEY;
            if key.vkCode == u32::from(VK_V) && physical {
                if matches!(message as u32, WM_KEYUP | WM_SYSKEYUP) {
                    if SUPPRESS_V.replace(false) {
                        return 1;
                    }
                } else if matches!(message as u32, WM_KEYDOWN | WM_SYSKEYDOWN) {
                    if SUPPRESS_V.get() {
                        return 1;
                    }
                    // The V event hasn't updated its state yet. Only read the modifiers.
                    let down = |key| GetAsyncKeyState(i32::from(key)) < 0;
                    let win_v = (down(VK_LWIN) || down(VK_RWIN))
                        && ![VK_CONTROL, VK_SHIFT, VK_MENU].into_iter().any(down);
                    if win_v && PostMessageW(WINDOW.get(), OPEN, 0, 0) != 0 {
                        SUPPRESS_V.set(true);
                        // Mark the Windows key as used in a chord so releasing it
                        // doesn't also open Start. Leave the real Win key events alone.
                        let neutral = |flags| INPUT {
                            r#type: INPUT_KEYBOARD,
                            Anonymous: INPUT_0 {
                                ki: KEYBDINPUT {
                                    wVk: 0xff,
                                    dwFlags: flags,
                                    ..Default::default()
                                },
                            },
                        };
                        let inputs = [neutral(0), neutral(KEYEVENTF_KEYUP)];
                        SendInput(
                            inputs.len() as u32,
                            inputs.as_ptr(),
                            size_of::<INPUT>() as i32,
                        );
                        return 1;
                    }
                }
            }
        }
        CallNextHookEx(null_mut(), code, message, data)
    }
}

#[cfg(test)]
#[test]
#[ignore = "sends Win+V on the interactive Windows desktop"]
fn win_v_posts_once() -> anyhow::Result<()> {
    use anyhow::ensure;
    use std::{
        thread,
        time::{Duration, Instant},
    };
    let shell = crate::shell::Shell::new()?;
    let _hook = WinV::install(shell.hwnd)?;
    let key = |vk, flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: flags,
                dwExtraInfo: TEST_KEY,
                ..Default::default()
            },
        },
    };
    let inputs = [
        key(VK_LWIN, 0),
        key(VK_V, 0),
        key(VK_V, 0),
        key(VK_V, KEYEVENTF_KEYUP),
        key(VK_LWIN, KEYEVENTF_KEYUP),
    ];
    ensure!(
        unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        } == inputs.len() as u32
    );
    let start = Instant::now();
    let mut requests = 0;
    while start.elapsed() < Duration::from_millis(250) {
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.message == OPEN {
                    requests += 1;
                    ShowWindow(shell.hwnd, SW_SHOW);
                    SetForegroundWindow(shell.hwnd);
                } else {
                    DispatchMessageW(&msg);
                }
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(requests, 1);
    assert_eq!(
        unsafe { GetForegroundWindow() },
        shell.hwnd,
        "Klip didn't receive foreground focus"
    );
    Ok(())
}
