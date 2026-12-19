//! Opt-in foreground test. Only ever target our controlled child edit window.
use super::*;
use crate::{
    App,
    paste::Target,
    shell::{Shell, wide},
    view::view,
    worker::Workers,
};
use klip::{config::Profile, store::Writer};
use std::{process::Command, time::Instant};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

// Exercise the OS hotkey path without stealing a common keyboard shortcut.
pub(crate) fn trigger(hwnd: HWND) -> Result<()> {
    unsafe {
        ensure!(
            [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN]
                .iter()
                .all(|k| GetAsyncKeyState(*k as i32) >= 0)
        );
        ensure!(RegisterHotKey(hwnd, 22, MOD_NOREPEAT, VK_F24 as u32) != 0);
        let input = |flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_F24,
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        };
        let keys = [input(0), input(KEYEVENTF_KEYUP)];
        ensure!(SendInput(2, keys.as_ptr(), size_of::<INPUT>() as i32) == 2);
        ready(|| PeekMessageW(&mut MSG::default(), hwnd, WM_HOTKEY, WM_HOTKEY, PM_REMOVE) != 0)?;
        UnregisterHotKey(hwnd, 22);
    }
    Ok(())
}

const SAMPLE: &str = "Klip test • café 42";

#[test]
#[ignore = "opens a disposable Brave window and temporarily moves keyboard focus"]
fn brave_address_bar_focus() -> Result<()> {
    let exe = std::env::var_os("KLIP_TEST_BRAVE")
        .ok_or_else(|| anyhow::anyhow!("Set KLIP_TEST_BRAVE to brave.exe"))?;
    let profile = tempfile::tempdir()?;
    let mut data = std::ffi::OsString::from("--user-data-dir=");
    data.push(profile.path());
    let mut child = Command::new(exe)
        .arg(data)
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-networking",
            "--disable-search-engine-choice-screen",
            "about:blank",
        ])
        .spawn()?;
    unsafe extern "system" fn find_window(hwnd: HWND, data: LPARAM) -> i32 {
        unsafe {
            let lookup = &mut *(data as *mut (u32, HWND));
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            let mut name = [0u16; 64];
            let len = GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32);
            if pid == lookup.0
                && IsWindowVisible(hwnd) != 0
                && String::from_utf16_lossy(&name[..len as usize]) == "Chrome_WidgetWin_1"
            {
                lookup.1 = hwnd;
                return 0;
            }
            1
        }
    }
    let result = (|| -> Result<()> {
        let shell = Shell::new()?;
        let started = Instant::now();
        let hwnd = loop {
            let mut lookup: (u32, HWND) = (child.id(), null_mut());
            unsafe {
                EnumWindows(Some(find_window), (&raw mut lookup) as isize);
            }
            if !lookup.1.is_null() {
                break lookup.1;
            }
            ensure!(
                started.elapsed() < Duration::from_secs(20),
                "Brave test window did not open"
            );
            thread::sleep(Duration::from_millis(80));
        };
        trigger(shell.hwnd)?;
        unsafe {
            SetForegroundWindow(hwnd);
        }
        ready(|| unsafe { GetForegroundWindow() == hwnd })?;
        unsafe {
            let key = |key, flags| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: key,
                        dwFlags: flags,
                        ..Default::default()
                    },
                },
            };
            let keys = [
                key(VK_CONTROL, 0),
                key(b'L' as u16, 0),
                key(b'L' as u16, KEYEVENTF_KEYUP),
                key(VK_CONTROL, KEYEVENTF_KEYUP),
            ];
            ensure!(SendInput(keys.len() as u32, keys.as_ptr(), size_of::<INPUT>() as i32) == 4);
        }
        thread::sleep(Duration::from_millis(250));
        trigger(shell.hwnd)?;
        ensure!(unsafe { GetForegroundWindow() } == hwnd);
        let target =
            Target::current().ok_or_else(|| anyhow::anyhow!("Brave address bar had no focus"))?;
        unsafe {
            ShowWindow(shell.hwnd, SW_SHOW);
            SetForegroundWindow(shell.hwnd);
            SetFocus(shell.edit);
        }
        ensure!(unsafe { GetForegroundWindow() } == shell.hwnd);
        ensure!(target.restore());
        unsafe {
            ShowWindow(shell.hwnd, SW_HIDE);
        }
        let returned = Instant::now();
        let immediate = target.has_focus();
        ready(|| target.has_focus())?;
        println!(
            "Brave address bar focus restored in {:?}, immediate={immediate}",
            returned.elapsed()
        );
        unsafe {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }
    result
}
fn ready(test: impl Fn() -> bool) -> Result<()> {
    let start = Instant::now();
    while !test() {
        ensure!(
            start.elapsed() < Duration::from_secs(2),
            "Foreground or result timeout"
        );
        thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

#[test]
#[ignore = "helper process for foreground_echo"]
fn edit_host() -> Result<()> {
    let path = std::env::var_os("KLIP_ECHO_FILE")
        .ok_or_else(|| anyhow::anyhow!("Run foreground_echo instead"))?;
    unsafe {
        let edit = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("EDIT"),
            w!(""),
            WS_VISIBLE | WS_POPUP | WS_BORDER | ES_AUTOHSCROLL as u32,
            60,
            60,
            360,
            48,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        );
        ensure!(!edit.is_null());
        SetForegroundWindow(edit);
        SetFocus(edit);
        std::fs::write(path, (edit as isize).to_string())?;
        SetTimer(edit, 1, 25, None);
        let start = Instant::now();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if msg.message == WM_TIMER {
                if GetWindowTextLengthW(edit) > 0 {
                    let mut txt = [0u16; 128];
                    let n = GetWindowTextW(edit, txt.as_mut_ptr(), 128);
                    ensure!(
                        String::from_utf16_lossy(&txt[..n as usize]) == SAMPLE,
                        "Incorrect echo"
                    );
                    DestroyWindow(edit);
                    return Ok(());
                }
                ensure!(
                    start.elapsed() < Duration::from_secs(6),
                    "No paste received"
                );
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    anyhow::bail!("Editor stopped before receiving text")
}

#[test]
#[ignore = "replaces clipboard and briefly focuses a synthetic test editor"]
fn foreground_echo() -> Result<()> {
    ensure!(std::env::var("KLIP_REPLACE_CLIPBOARD").as_deref() == Ok("yes"));
    let dir = tempfile::tempdir()?;
    let profile = Profile::acquire(dir.path().to_owned())?;
    let file = dir.path().join("test-hwnd");
    let db = Writer::open(&profile.db)?;
    db.add(
        &Clip {
            kind: Kind::Text,
            text: SAMPLE.into(),
            source: None,
        },
        now(),
    )?;
    let shell = Shell::new()?;
    let formats = Formats::register()?;
    let workers = Workers::start(&profile.db, db, Wake(shell.hwnd as isize))?;
    let mut app = App {
        shell,
        workers,
        profile,
        formats,
        listener: None,
        visible: false,
        target: None,
        generation: 0,
        fetching: None,
        replay: None,
        last_error: None,
    };
    let mut child = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "clipboard::echo::edit_host",
            "--ignored",
            "--nocapture",
        ])
        .env("KLIP_ECHO_FILE", &file)
        .spawn()?;
    let result = (|| -> Result<()> {
        ready(|| file.exists())?;
        let edit = std::fs::read_to_string(&file)?.parse::<isize>()? as HWND;
        trigger(app.shell.hwnd)?;
        unsafe {
            SetForegroundWindow(edit);
        }
        ready(|| unsafe { GetForegroundWindow() == edit })?;
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(edit, &mut pid);
        }
        ensure!(pid == child.id());
        trigger(app.shell.hwnd)?;
        let target =
            Target::current().ok_or_else(|| anyhow::anyhow!("Test editor has no focus"))?;
        let start = Instant::now();
        app.open(true);
        ensure!(app.target == Some(target));
        unsafe {
            windows_sys::Win32::Graphics::Gdi::UpdateWindow(app.shell.hwnd);
        }
        ensure!(
            unsafe { GetForegroundWindow() } == app.shell.hwnd,
            "Could not foreground palette"
        );
        unsafe {
            SetWindowTextW(app.shell.edit, wide("klip caf").as_ptr());
        }
        app.search(true);
        let mut msg = MSG::default();
        while view(|v| v.loading) {
            app.answer();
            ensure!(start.elapsed() < Duration::from_secs(2));
            thread::sleep(Duration::from_millis(2));
        }
        ensure!(view(|v| v.rows.len()) == 1);
        println!("first results {:?}", start.elapsed());
        let paste = Instant::now();
        app.key(VK_RETURN);
        while app.fetching.is_some() || app.replay.is_some() {
            ensure!(paste.elapsed() < Duration::from_secs(2));
            app.answer();
            unsafe {
                while PeekMessageW(&mut msg, null_mut(), WM_TIMER, WM_TIMER, PM_REMOVE) != 0 {
                    if msg.wParam == crate::shell::REPLAY {
                        app.attempt();
                    }
                }
            }
            thread::sleep(Duration::from_millis(2));
        }
        ensure!(child.wait()?.success(), "Test editor did not confirm paste");
        println!("paste to editor exit {:?}", paste.elapsed());
        Ok(())
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    result
}
