//! Claude Code's Windows policy documents. Never put their contents in diagnostics.

use serde_json::{Map, Value};

#[cfg(windows)]
pub(super) enum Hive {
    Machine,
    User,
}

#[cfg(windows)]
impl Hive {
    /// Read the Settings string, distinguishing missing policy from unknown policy.
    pub(super) fn read(&self) -> Result<Option<Map<String, Value>>, String> {
        use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
        use windows_sys::Win32::System::Registry::{
            HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_ANY, RegGetValueW,
        };
        use windows_sys::core::w;

        let (name, root) = match self {
            Self::Machine => ("HKLM", HKEY_LOCAL_MACHINE),
            Self::User => ("HKCU", HKEY_CURRENT_USER),
        };
        let key = format!(r"{name}\SOFTWARE\Policies\ClaudeCode");
        let unknown = || format!(r"cannot read {key}\Settings");
        let output = std::process::Command::new("reg.exe")
            .args(["query", &key, "/v", "Settings"])
            .output()
            .map_err(|_| unknown())?;
        if output.status.success() {
            return parse(&output.stdout).map(Some).map_err(|_| unknown());
        }
        // reg.exe exits 1 for both absence and access denied. Ask Windows for
        // the error code instead of matching localized text on stderr.
        if output.status.code() == Some(1) {
            // SAFETY: predefined hive, static NUL-terminated names, no data or
            // size requested. All three output pointers are optional.
            let status = unsafe {
                RegGetValueW(
                    root,
                    w!(r"SOFTWARE\Policies\ClaudeCode"),
                    w!("Settings"),
                    RRF_RT_ANY,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if status == ERROR_FILE_NOT_FOUND {
                return Ok(None);
            }
        }
        Err(unknown())
    }
}

fn parse(output: &[u8]) -> Result<Map<String, Value>, ()> {
    let text = std::str::from_utf8(output).map_err(|_| ())?;
    let (_, row) = text.trim_start().split_once('\n').ok_or(())?;
    let (name, rest) = row.trim_start().split_once(char::is_whitespace).ok_or(())?;
    let (kind, json) = rest
        .trim_start()
        .split_once(char::is_whitespace)
        .ok_or(())?;
    if !name.eq_ignore_ascii_case("Settings") || !matches!(kind, "REG_SZ" | "REG_EXPAND_SZ") {
        return Err(());
    }
    serde_json::from_str(json).map_err(|_| ())
}

#[cfg(test)]
mod test;
