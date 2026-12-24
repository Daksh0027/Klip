use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    env,
    fs::{self, File},
    path::{Path, PathBuf},
};

pub struct Profile {
    pub root: PathBuf,
    pub db: PathBuf,
    _lock: File,
}

impl Profile {
    pub fn open(portable: bool) -> Result<Self> {
        Self::acquire(Self::root(portable)?)
    }

    pub fn root(portable: bool) -> Result<PathBuf> {
        Ok(if portable {
            env::current_exe()?
                .parent()
                .context("Missing executable directory")?
                .to_owned()
        } else {
            PathBuf::from(env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is missing")?)
                .join("Klip")
        })
    }

    pub fn acquire(root: PathBuf) -> Result<Self> {
        fs::create_dir_all(&root).context("Cannot create the data directory")?;
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("klip.lockfile"))
            .context("Klip needs a writable data directory")?;
        lock.try_lock().context("Klip is already running for this profile or the lock is unavailable. Check the system tray.")?;
        Ok(Self {
            db: root.join("klip.db"),
            root,
            _lock: lock,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub hotkey: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replace_win_v: bool,
    #[serde(default = "enabled")]
    pub ocr_enabled: bool,
    #[serde(default)]
    pub keep_model_warm: bool,
}

fn enabled() -> bool {
    true
}

impl Settings {
    pub fn load(root: &Path) -> Result<Self> {
        let path = root.join("settings.json");
        if !path.try_exists()? {
            fs::write(&path, "{\n  \"hotkey\": \"Ctrl+Shift+V\"\n}\n")?;
        }
        Ok(serde_json::from_slice(&fs::read(path)?)?)
    }

    pub fn binding(&self) -> Result<(u32, u32)> {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
        let mut mods = MOD_NOREPEAT;
        let name = self.hotkey.to_ascii_uppercase();
        let mut parts = name.split('+').map(str::trim);
        let key = parts.next_back().unwrap_or_default().as_bytes();
        ensure!(
            key.len() == 1 && key[0].is_ascii_alphanumeric(),
            "Choose one letter or number"
        );
        for m in parts {
            let flag = match m {
                "CTRL" => MOD_CONTROL,
                "SHIFT" => MOD_SHIFT,
                "ALT" => MOD_ALT,
                "WIN" => MOD_WIN,
                _ => anyhow::bail!("Unknown modifier"),
            };
            ensure!(mods & flag == 0, "Repeated modifier");
            mods |= flag;
        }
        ensure!(
            mods & (MOD_CONTROL | MOD_ALT | MOD_WIN) != 0,
            "Include Ctrl, Alt or Win"
        );
        ensure!(
            mods != (MOD_CONTROL | MOD_NOREPEAT) || !b"CVX".contains(&key[0]),
            "Keep the standard copy, paste and cut shortcuts available"
        );
        Ok((mods, key[0] as u32))
    }

    pub fn save(&self, root: &Path) -> Result<()> {
        let temporary = root.join("settings.json.tmp");
        fs::write(&temporary, serde_json::to_vec_pretty(self)?)?;
        fs::rename(temporary, root.join("settings.json"))?;
        Ok(())
    }
}
