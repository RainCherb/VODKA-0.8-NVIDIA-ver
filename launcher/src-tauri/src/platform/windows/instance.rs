use std::path::PathBuf;
pub(crate) fn launcher_path(_: &tauri::AppHandle) -> std::io::Result<PathBuf> {
    std::env::current_exe()
}

#[test]
fn v085_portable_process_sets_the_edition_app_id() {
    use crate::windows_identity::{APP_ID, set_app_id};
    use ::windows::Win32::{
        System::Com::CoTaskMemFree, UI::Shell::GetCurrentProcessExplicitAppUserModelID,
    };
    set_app_id();
    // SAFETY: the getter returns a COM-owned NUL-terminated UTF-16 string.
    let actual = unsafe {
        let id = GetCurrentProcessExplicitAppUserModelID().unwrap();
        let value = id.to_string();
        CoTaskMemFree(Some(id.as_ptr().cast()));
        value.unwrap()
    };
    assert_eq!(actual, APP_ID);
    let config: serde_json::Value =
        serde_json::from_str(include_str!("../../../tauri.conf.json")).unwrap();
    assert_eq!(config["identifier"], APP_ID);
}
