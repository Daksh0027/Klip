use super::*;
use klip::store::{Clip, Kind, Reader, now};
use std::thread;
use windows_sys::Win32::Graphics::Gdi::*;

#[test]
fn native_palette_search() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let profile = Profile::acquire(tmp.path().to_owned())?;
    let db = Writer::open(&profile.db)?;
    let shell = Shell::new()?;
    let wake = Wake(shell.hwnd as isize);
    let workers = Workers::start(&profile.db, db, wake)?;
    let mut app = App {
        listener: None,
        workers,
        shell,
        profile,
        formats: Formats::register()?,
        visible: true,
        target: None,
        generation: 0,
        fetching: None,
        replay: None,
        last_error: None,
    };
    let reader = Reader::open(&app.profile.db)?;
    let entries = [
        (
            "Connection reset by peer during deployment",
            "WindowsTerminal.exe",
        ),
        ("Review the release checklist before Friday", "Notepad.exe"),
        ("SELECT * FROM invoices WHERE paid = 0;", "Code.exe"),
        ("C:\\Projects\\Klip\\docs\\design-review.md", "explorer.exe"),
        ("https://example.org/guides/getting-started", "msedge.exe"),
        (
            "1. Collect feedback  2. Refine the palette  3. Publish",
            "Notepad.exe",
        ),
        ("git log --oneline -10", "WindowsTerminal.exe"),
        ("Design notes for the compact layout", "Code.exe"),
        ("Next sprint planning · 14:30", "Notepad.exe"),
        ("cargo build --release", "WindowsTerminal.exe"),
    ];
    for (i, (s, src)) in entries.iter().enumerate() {
        app.workers.write.send(Change::Capture(
            Clip {
                kind: if i == 3 { Kind::Files } else { Kind::Text },
                text: s.to_string(),
                source: Some(src.to_string()),
            },
            now() - i as i64 * 360000,
        ))?;
    }
    let start = Instant::now();
    while reader.search("")?.len() != entries.len() {
        ensure!(start.elapsed() < Duration::from_secs(3));
        thread::sleep(Duration::from_millis(5));
    }
    let settle = |a: &mut App| -> Result<()> {
        let t = Instant::now();
        while view(|v| v.loading) {
            a.answer();
            ensure!(t.elapsed() < Duration::from_secs(3));
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    };
    app.search(true);
    settle(&mut app)?;
    assert_eq!(view(|v| v.rows.len()), entries.len());
    if std::env::var_os("KLIP_PREVIEW").is_some() {
        preview(&app.shell)?;
    }
    app.key(VK_DOWN);
    assert_eq!(view(|v| v.selected), 1);
    for input in ["check", "invoices", "conn res"] {
        unsafe {
            SetWindowTextW(app.shell.edit, wide(input).as_ptr());
        }
        app.search(true);
    }
    settle(&mut app)?;
    assert_eq!(view(|v| v.rows.len()), 1);
    assert_eq!(view(|v| v.rows[0].preview.clone()), entries[0].0);
    theme_update(&mut app.shell);
    app.hide();
    assert!(view(|v| v.rows.is_empty()));
    Ok(())
}

fn theme_update(shell: &mut Shell) {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let expected = theme::Theme::system();
    let mut stale = expected;
    stale.surface ^= 0xffffff;
    theme::set(stale);
    unsafe {
        SendMessageW(shell.hwnd, WM_THEMECHANGED, 0, 0);
        let mut msg = MSG::default();
        assert_ne!(
            PeekMessageW(
                &mut msg,
                shell.hwnd,
                THEME_CHANGED,
                THEME_CHANGED,
                PM_REMOVE
            ),
            0
        );
        shell.refresh_theme();
        let dc = CreateCompatibleDC(null_mut());
        SendMessageW(
            shell.hwnd,
            WM_CTLCOLOREDIT,
            dc as usize,
            shell.edit as isize,
        );
        assert_eq!(GetBkColor(dc), expected.surface);
        assert_eq!(GetTextColor(dc), expected.text);
        DeleteDC(dc);
    }
    assert!(theme::current() == expected);
}

#[test]
#[ignore = "briefly draws two test windows to verify Windows Acrylic"]
fn desktop_acrylic() -> Result<()> {
    use windows_sys::Win32::{
        Graphics::Dwm::{
            DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DwmFlush, DwmGetWindowAttribute,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::*,
    };
    let shell = Shell::new()?;
    ensure!(
        view(|v| v.acrylic),
        "Windows Acrylic is disabled or unavailable"
    );
    unsafe {
        let mut value = 0;
        ensure!(
            DwmGetWindowAttribute(
                shell.hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE as u32,
                (&raw mut value).cast(),
                size_of_val(&value) as u32
            ) >= 0
        );
        assert_eq!(value, DWMSBT_TRANSIENTWINDOW);
        let name = w!("KlipAcrylicTest");
        let instance = GetModuleHandleW(std::ptr::null());
        let class = WNDCLASSW {
            lpfnWndProc: Some(DefWindowProcW),
            hInstance: instance,
            lpszClassName: name,
            ..Default::default()
        };
        ensure!(RegisterClassW(&class) != 0);
        let mut bounds = Default::default();
        GetWindowRect(shell.hwnd, &mut bounds);
        let backdrop = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            name,
            std::ptr::null(),
            WS_POPUP,
            bounds.left - 40,
            bounds.top - 40,
            bounds.right - bounds.left + 80,
            bounds.bottom - bounds.top + 80,
            null_mut(),
            null_mut(),
            instance,
            std::ptr::null(),
        );
        ensure!(!backdrop.is_null());
        let blue = CreateSolidBrush(theme::rgb(0, 0, 255));
        let red = CreateSolidBrush(theme::rgb(255, 0, 0));
        ShowWindow(backdrop, SW_SHOWNOACTIVATE);
        SetWindowPos(
            shell.hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOMOVE | SWP_SHOWWINDOW,
        );
        crate::clipboard::echo::trigger(shell.hwnd)?;
        SetForegroundWindow(shell.hwnd);
        ensure!(
            GetForegroundWindow() == shell.hwnd,
            "The test window could not take focus"
        );
        UpdateWindow(shell.hwnd);
        let sample = |brush: HBRUSH| {
            SetClassLongPtrW(backdrop, GCLP_HBRBACKGROUND, brush as isize);
            InvalidateRect(backdrop, std::ptr::null(), 1);
            UpdateWindow(backdrop);
            DwmFlush();
            thread::sleep(Duration::from_millis(100));
            let screen = GetDC(null_mut());
            let color = GetPixel(screen, (bounds.left + bounds.right) / 2, bounds.bottom - 95);
            ReleaseDC(null_mut(), screen);
            color
        };
        let first = sample(blue);
        let second = sample(red);
        DestroyWindow(backdrop);
        UnregisterClassW(name, instance);
        DeleteObject(blue);
        DeleteObject(red);
        println!("Acrylic sample colors: {first:06x}, {second:06x}");
        assert_ne!(
            first, second,
            "Expected background color to affect the palette"
        );
        assert_ne!(first, theme::rgb(0, 0, 255), "Expected a tinted backdrop");
        assert_ne!(second, theme::rgb(255, 0, 0), "Expected a tinted backdrop");
    }
    Ok(())
}

// Optional off-screen render of the synthetic fixture only. No screen capture.
fn preview(shell: &Shell) -> Result<()> {
    let (w, h) = (view::WIDTH, view::HEIGHT);
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = w;
        info.bmiHeader.biHeight = -h;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut bits = null_mut();
        let bmp = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        ensure!(!bmp.is_null());
        let old = SelectObject(dc, bmp);
        SetBkMode(dc, TRANSPARENT as i32);
        view(|v| v.render(dc));
        SetViewportOrgEx(dc, view::EDIT_X, view::EDIT_Y, null_mut());
        SendMessageW(shell.edit, WM_PRINTCLIENT, dc as usize, PRF_CLIENT as isize);
        GdiFlush();
        std::fs::write(
            "target/palette.bgra",
            std::slice::from_raw_parts(bits.cast::<u8>(), (w * h * 4) as usize),
        )?;
        SelectObject(dc, old);
        DeleteObject(bmp);
        DeleteDC(dc);
    }
    Ok(())
}
