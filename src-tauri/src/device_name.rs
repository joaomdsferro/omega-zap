//! The name the phone lists this computer under: "Omega Zap - <label>".
//! Sent while linking, so a new label only shows on the next link.

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use tauri::State;

use crate::account::lock;

const APP: &str = "Omega Zap";
const FILE: &str = "device-name.txt";
/// Long labels get cut short in the phone's list anyway.
const MAX_CHARS: usize = 40;

pub struct DeviceName {
    file: PathBuf,
    label: Mutex<String>,
}

impl DeviceName {
    pub fn new(dir: PathBuf) -> Self {
        let file = dir.join(FILE);
        let label = fs::read_to_string(&file).map(|s| clean(&s)).unwrap_or_else(|_| clean(&hostname()));
        Self { file, label: Mutex::new(label) }
    }

    pub fn label(&self) -> String {
        lock(&self.label).clone()
    }

    /// What the phone shows.
    pub fn full(&self) -> String {
        let label = self.label();
        if label.is_empty() { APP.to_string() } else { format!("{APP} - {label}") }
    }

    fn set(&self, label: &str) -> std::io::Result<String> {
        let label = clean(label);
        fs::write(&self.file, &label)?;
        *lock(&self.label) = label.clone();
        Ok(label)
    }
}

/// One line, trimmed, at most `MAX_CHARS` characters.
fn clean(label: &str) -> String {
    let line = label.lines().next().unwrap_or_default();
    line.chars().filter(|c| !c.is_control()).take(MAX_CHARS).collect::<String>().trim().to_string()
}

/// The computer's own name, as the system shows it to people where it can.
fn hostname() -> String {
    #[cfg(target_os = "macos")]
    if let Ok(out) = std::process::Command::new("scutil").args(["--get", "ComputerName"]).output()
        && out.status.success()
    {
        return String::from_utf8_lossy(&out.stdout).into_owned();
    }
    #[cfg(windows)]
    if let Ok(name) = std::env::var("COMPUTERNAME") {
        return name;
    }
    ["/proc/sys/kernel/hostname", "/etc/hostname"]
        .iter()
        .find_map(|path| fs::read_to_string(path).ok().filter(|s| !s.trim().is_empty()))
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_default()
}

#[tauri::command]
pub fn device_label(names: State<'_, DeviceName>) -> String {
    names.label()
}

/// Saves the label and returns it as it was kept.
#[tauri::command]
pub fn set_device_label(names: State<'_, DeviceName>, label: String) -> Result<String, String> {
    names.set(&label).map_err(|e| format!("The name was not saved: {e}"))
}

#[cfg(test)]
mod tests {
    use super::clean;

    #[test]
    fn cleans_labels() {
        assert_eq!(clean("  laptop\n"), "laptop");
        assert_eq!(clean("a\nb"), "a");
        assert_eq!(clean(&"x".repeat(60)).len(), 40);
        assert_eq!(clean("\t"), "");
    }
}
