use anyhow::{Result, ensure};
use std::{ffi::OsStr, io, os::windows::ffi::OsStrExt, path::Path, ptr::null_mut};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::*,
    },
    core::{PCWSTR, w},
};

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE: PCWSTR = w!("Klip");

fn command(executable: &Path, portable: bool) -> Result<Vec<u16>> {
    let mut command = vec![u16::from(b'"')];
    command.extend(executable.as_os_str().encode_wide());
    command.push(u16::from(b'"'));
    if portable {
        command.extend(OsStr::new(" --portable").encode_wide());
    }
    ensure!(
        command.len() <= 260,
        "Move Klip to a shorter folder path before enabling startup."
    );
    command.push(0);
    Ok(command)
}

fn entry_status(key: PCWSTR, value: PCWSTR) -> Result<bool> {
    let mut len = 0;
    match unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            value,
            RRF_RT_ANY,
            null_mut(),
            null_mut(),
            &mut len,
        )
    } {
        ERROR_SUCCESS => Ok(true),
        ERROR_FILE_NOT_FOUND => Ok(false),
        error => Err(io::Error::from_raw_os_error(error as i32).into()),
    }
}

fn write_entry(key: PCWSTR, value: PCWSTR, command: Option<&[u16]>) -> Result<()> {
    let status = unsafe {
        if let Some(command) = command {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key,
                value,
                REG_SZ,
                command.as_ptr().cast(),
                size_of_val(command) as u32,
            )
        } else {
            let result = RegDeleteKeyValueW(HKEY_CURRENT_USER, key, value);
            if result == ERROR_FILE_NOT_FOUND {
                return Ok(());
            }
            result
        }
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32).into());
    }
    Ok(())
}

pub fn registered() -> Result<bool> {
    entry_status(RUN_KEY, VALUE)
}

pub fn toggle(portable: bool) -> Result<bool> {
    let enabled = !registered()?;
    set(enabled, portable)?;
    Ok(enabled)
}

pub fn set(enabled: bool, portable: bool) -> Result<()> {
    let command = enabled
        .then(|| command(&std::env::current_exe()?, portable))
        .transpose()?;
    write_entry(RUN_KEY, VALUE, command.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_registry_value_roundtrip() -> Result<()> {
        let test_key: Vec<u16> = format!("Software\\Klip Startup Test {}", std::process::id())
            .encode_utf16()
            .chain([0])
            .collect();
        let key = test_key.as_ptr();
        let arguments = command(Path::new(r"C:\Example Folder\Klip.exe"), true)?;
        assert_eq!(
            String::from_utf16_lossy(&arguments[..arguments.len() - 1]),
            r#""C:\Example Folder\Klip.exe" --portable"#
        );
        assert!(!entry_status(key, VALUE)?);
        write_entry(key, VALUE, Some(&arguments))?;
        let read = entry_status(key, VALUE);
        let remove = write_entry(key, VALUE, None);
        let after = entry_status(key, VALUE);
        unsafe {
            RegDeleteKeyW(HKEY_CURRENT_USER, key);
        }
        assert!(read?);
        remove?;
        assert!(!after?);
        Ok(())
    }
}
