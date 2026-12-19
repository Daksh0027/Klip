use std::{mem::size_of, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::*,
    Security::*,
    System::{DataExchange::*, Threading::*},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    window: HWND,
    focus: HWND,
    process: u32,
    thread: u32,
}

fn integrity(process: HANDLE) -> Option<u32> {
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        // Storage for the mandatory label and its inline SID, pointer aligned.
        let mut info = [0usize; 64];
        let mut size = 0;
        let ok = GetTokenInformation(
            token,
            TokenIntegrityLevel,
            info.as_mut_ptr().cast(),
            size_of_val(&info) as u32,
            &mut size,
        );
        CloseHandle(token);
        if ok == 0 {
            return None;
        }
        let sid = (*info.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
        let last = (*GetSidSubAuthorityCount(sid)).checked_sub(1)?;
        Some(*GetSidSubAuthority(sid, last.into()))
    }
}

impl Target {
    pub fn current() -> Option<Self> {
        unsafe {
            let window = GetForegroundWindow();
            if window.is_null() || window == GetShellWindow() {
                return None;
            }
            let mut process = 0;
            let thread = GetWindowThreadProcessId(window, &mut process);
            if thread == 0 || process == GetCurrentProcessId() {
                return None;
            }
            let mut gui = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            if GetGUIThreadInfo(thread, &mut gui) == 0 || gui.hwndFocus.is_null() {
                return None;
            }
            Some(Self {
                window,
                process,
                thread,
                focus: gui.hwndFocus,
            })
        }
    }
    pub fn restore(self) -> bool {
        unsafe {
            let mut pid = 0;
            if GetWindowThreadProcessId(self.window, &mut pid) != self.thread || pid != self.process
            {
                return false;
            }
            let target = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if target.is_null() {
                return false;
            }
            let allowed = integrity(target)
                .zip(integrity(GetCurrentProcess()))
                .is_some_and(|(to, from)| to <= from);
            CloseHandle(target);
            allowed
                && (GetForegroundWindow() == self.window || SetForegroundWindow(self.window) != 0)
        }
    }

    #[cfg(test)]
    pub(crate) fn has_focus(self) -> bool {
        matches!(self.readiness(null_mut()), Focus::Ready)
    }

    fn readiness(self, palette: HWND) -> Focus {
        unsafe {
            let foreground = GetForegroundWindow();
            if foreground.is_null() || foreground == palette {
                return Focus::Restoring;
            }
            if foreground != self.window {
                return Focus::Changed;
            }
            let mut process = 0;
            if GetWindowThreadProcessId(foreground, &mut process) != self.thread
                || process != self.process
            {
                return Focus::Changed;
            }
            if Self::current() == Some(self) {
                Focus::Ready
            } else {
                // The top-level window can activate before the browser has restored its edit focus.
                Focus::Restoring
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Focus {
    Ready,
    Restoring,
    Changed,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    Wait,
    FocusChanged,
    ClipboardChanged,
    Blocked,
    Partial,
}

fn event(key: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                ..Default::default()
            },
        },
    }
}

fn deliver(
    focus: Focus,
    unchanged: bool,
    held: bool,
    mut send: impl FnMut(&[INPUT]) -> u32,
) -> Outcome {
    if !unchanged {
        return Outcome::ClipboardChanged;
    }
    match focus {
        Focus::Changed => return Outcome::FocusChanged,
        Focus::Restoring => return Outcome::Wait,
        Focus::Ready if held => return Outcome::Wait,
        Focus::Ready => {}
    }
    let chord = [
        event(VK_CONTROL, false),
        event(VK_V, false),
        event(VK_V, true),
        event(VK_CONTROL, true),
    ];
    match send(&chord) {
        4 => Outcome::Sent,
        0 => Outcome::Blocked,
        n => {
            // No retry of V. Release only keys left down by the partial sequence.
            if n == 2 {
                send(&chord[2..]);
            } else {
                send(&chord[3..]);
            }
            Outcome::Partial
        }
    }
}

pub fn attempt(owner: HWND, target: Target, sequence: u32) -> Outcome {
    unsafe {
        let held = [
            VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN, VK_RETURN, VK_V,
        ]
        .iter()
        .any(|key| GetAsyncKeyState(*key as i32) < 0);
        let unchanged = sequence != 0
            && GetClipboardSequenceNumber() == sequence
            && GetClipboardOwner() == owner;
        deliver(target.readiness(owner), unchanged, held, |keys| {
            SendInput(keys.len() as u32, keys.as_ptr(), size_of::<INPUT>() as i32)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unsafe_or_held_never_injects() {
        for (f, c, h, out) in [
            (Focus::Changed, true, false, Outcome::FocusChanged),
            (Focus::Restoring, true, false, Outcome::Wait),
            (Focus::Restoring, false, false, Outcome::ClipboardChanged),
            (Focus::Ready, false, false, Outcome::ClipboardChanged),
            (Focus::Ready, true, true, Outcome::Wait),
        ] {
            assert_eq!(deliver(f, c, h, |_| panic!("unexpected injection")), out);
        }
    }
    #[test]
    fn failed_delivery_is_never_retried() {
        for n in 0..=4 {
            let mut calls = 0;
            let out = deliver(Focus::Ready, true, false, |keys| {
                calls += 1;
                if calls == 1 {
                    assert_eq!(keys.len(), 4);
                    return n;
                }
                assert!(
                    keys.iter()
                        .all(|k| unsafe { k.Anonymous.ki.dwFlags == KEYEVENTF_KEYUP })
                );
                keys.len() as u32
            });
            assert_eq!(out == Outcome::Sent, n == 4);
            assert_eq!(calls, if n == 0 || n == 4 { 1 } else { 2 });
        }
    }
}
