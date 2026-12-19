use std::{cell::Cell, ptr::null_mut};
use windows_sys::{
    Win32::{
        Graphics::{Dwm::DwmGetColorizationColor, Gdi::*},
        System::Registry::*,
        UI::{
            Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

pub const fn rgb(r: u32, g: u32, b: u32) -> u32 {
    r | g << 8 | b << 16
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub surface: u32,
    pub footer: u32,
    pub text: u32,
    pub muted: u32,
    pub border: u32,
    pub divider: u32,
    pub accent: u32,
    pub icon: u32,
    pub selected: u32,
    pub selected_text: u32,
    pub contrast: bool,
    pub transparency: bool,
}

fn tint(base: u32, toward: u32, percent: u32) -> u32 {
    let channel = |shift| {
        (((base >> shift) & 255u32) * (100 - percent) + ((toward >> shift) & 255u32) * percent)
            / 100u32
    };
    rgb(channel(0), channel(8), channel(16))
}

pub fn luminance(color: u32) -> f64 {
    let linear = |shift| {
        let n = f64::from((color >> shift) & 255u32) / 255.0;
        if n <= 0.04045 {
            n / 12.92
        } else {
            ((n + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(0) + 0.7152 * linear(8) + 0.0722 * linear(16)
}

fn ratio(a: u32, b: u32) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

impl Theme {
    fn standard(dark: bool, color: u32) -> Self {
        let (surface, footer, text, muted, border, divider) = if dark {
            (0x202020, 0x292929, 0xf5f5f5, 0xcccccc, 0x515151, 0x383838)
        } else {
            (0xffffff, 0xf7f7f7, 0x1b1b1b, 0x565656, 0xbebebe, 0xe5e5e5)
        };
        let selected = tint(surface, color, if dark { 24 } else { 13 });
        let accent = (0..=100)
            .step_by(5)
            .map(|p| tint(color, text, p))
            .find(|&c| ratio(c, surface) >= 4.5 && ratio(c, selected) >= 4.5)
            .unwrap_or(text);
        Self {
            surface,
            footer,
            text,
            muted,
            border,
            divider,
            accent,
            icon: color,
            selected,
            selected_text: text,
            contrast: false,
            transparency: true,
        }
    }

    pub fn system() -> Self {
        unsafe {
            let mut contrast = HIGHCONTRASTW {
                cbSize: size_of::<HIGHCONTRASTW>() as u32,
                ..Default::default()
            };
            if SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                (&raw mut contrast).cast(),
                0,
            ) != 0
                && contrast.dwFlags & HCF_HIGHCONTRASTON != 0
            {
                let surface = GetSysColor(COLOR_WINDOW);
                let text = GetSysColor(COLOR_WINDOWTEXT);
                let selected = GetSysColor(COLOR_HIGHLIGHT);
                return Self {
                    surface,
                    footer: surface,
                    text,
                    muted: text,
                    border: text,
                    divider: text,
                    accent: text,
                    icon: selected,
                    selected,
                    selected_text: GetSysColor(COLOR_HIGHLIGHTTEXT),
                    contrast: true,
                    transparency: false,
                };
            }

            let preference = |name| {
                let mut value = 1u32;
                let mut size = size_of::<u32>() as u32;
                let status = RegGetValueW(
                    HKEY_CURRENT_USER,
                    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                    name,
                    RRF_RT_REG_DWORD,
                    null_mut(),
                    (&raw mut value).cast(),
                    &mut size,
                );
                status != 0 || value != 0
            };
            let mut argb = 0u32;
            let mut opaque = 0;
            let color = if DwmGetColorizationColor(&mut argb, &mut opaque) >= 0 {
                rgb((argb >> 16) & 255, (argb >> 8) & 255, argb & 255)
            } else {
                rgb(0, 120, 212)
            };
            let mut theme = Self::standard(!preference(w!("AppsUseLightTheme")), color);
            theme.transparency = preference(w!("EnableTransparency"));
            theme
        }
    }
}

thread_local! {static THEME: Cell<Theme> = Cell::new(Theme::system());}

pub fn current() -> Theme {
    THEME.get()
}

pub fn set(theme: Theme) {
    THEME.set(theme);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accent_and_row_text_have_contrast_in_light_and_dark() {
        for dark in [false, true] {
            for color in [
                0,
                0xffffff,
                rgb(255, 0, 0),
                rgb(0, 120, 212),
                rgb(250, 225, 20),
            ] {
                let theme = Theme::standard(dark, color);
                for background in [theme.surface, theme.selected] {
                    for text in [theme.text, theme.accent, theme.muted] {
                        assert!(ratio(text, background) >= 4.5);
                    }
                }
            }
        }
    }
}
