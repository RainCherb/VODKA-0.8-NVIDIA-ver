//! Keep both portable executables and their shell link in one Windows taskbar
//! group. This ID must match the launcher's Tauri identifier across updates.
pub(crate) const APP_ID: &str = "app.raincherb.vodka.nvidia";

pub(crate) fn set_app_id() {
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SetCurrentProcessExplicitAppUserModelID(appid: *const u16) -> i32;
    }
    let id: Vec<u16> = APP_ID.encode_utf16().chain([0]).collect();
    // SAFETY: the UTF-16 buffer is NUL-terminated and lives through the call.
    let result = unsafe { SetCurrentProcessExplicitAppUserModelID(id.as_ptr()) };
    if result < 0 {
        // A shell without taskbar support must not prevent startup.
        eprintln!("Setting Windows application identity failed: {result:#x}");
    }
}
