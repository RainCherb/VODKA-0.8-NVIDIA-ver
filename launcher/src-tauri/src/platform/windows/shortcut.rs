use std::{
    ffi::OsString,
    fs::File,
    io::Read,
    os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
};

use crate::{quick_play::ARG, shortcut::Entry, windows_identity::APP_ID};
#[cfg(test)]
use ::windows::Win32::System::Com::STGM_READ;
use ::windows::Win32::{
    Storage::EnhancedStorage::PKEY_AppUserModel_ID,
    System::{
        Com::StructuredStorage::{PROPVARIANT, PVCHF_DEFAULT, PropVariantChangeType},
        Variant::VT_LPWSTR,
    },
    UI::Shell::PropertiesSystem::IPropertyStore,
};
use ::windows::{
    Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            DELETE, FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
            FILE_SHARE_READ, FileDispositionInfo, SetFileInformationByHandle,
        },
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize, IPersistFile, IPersistStream,
        },
        UI::{
            Shell::{
                IShellLinkDataList, IShellLinkW, SHCreateMemStream, SLDF_RUNAS_USER, ShellLink,
            },
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    },
    core::{HSTRING, Interface},
};
use anyhow::{Context, Result, ensure};

pub(crate) const NAME: &str = "VODKA - NVIDIA ver.lnk";
pub(crate) const ALTERNATE: Option<&str> = Some("VODKA - NVIDIA ver (quick play).lnk");
const PLAY: &str = "Play VODKA - NVIDIA ver.";

fn with_link<T>(action: impl FnOnce(&IShellLinkW, &IPersistFile) -> Result<T>) -> Result<T> {
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: every successful CoInitializeEx, including S_FALSE, needs a matching call.
            unsafe { CoUninitialize() }
        }
    }
    // SAFETY: all interfaces stay on this thread and drop before the apartment.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
    let _apartment = Apartment;
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)? };
    let file = link.cast()?;
    action(&link, &file)
}

fn string(buf: &[u16]) -> OsString {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..len])
}

pub(crate) fn inspect(path: &Path, exe: &Path) -> Result<Option<Entry>> {
    inspect_file(&File::open(path)?, exe)
}

fn inspect_file(file: &File, exe: &Path) -> Result<Option<Entry>> {
    // Parse the exact handle we will mark for deletion. Never reopen the
    // desktop name through COM, and bound reads of unrelated desktop files.
    const LIMIT: u64 = 1024 * 1024;
    let mut data = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut data)?;
    if data.is_empty() || data.len() as u64 > LIMIT {
        #[cfg(test)]
        eprintln!("Shortcut bytes: {}", data.len());
        return Ok(None);
    }
    with_link(|link, _| {
        let mut target = [0; 32768];
        let mut args = [0; 256];
        let mut description = [0; 256];
        // SAFETY: the buffers live through each call. Do not resolve or execute the target.
        unsafe {
            let stream = SHCreateMemStream(Some(&data)).context("Reading the desktop shortcut")?;
            if let Err(_error) = link.cast::<IPersistStream>()?.Load(&stream) {
                #[cfg(test)]
                eprintln!("Shortcut IPersistStream.Load failed: {_error}");
                return Ok(None);
            }
            link.GetPath(&mut target, std::ptr::null_mut(), 0)?;
            link.GetArguments(&mut args)?;
            link.GetDescription(&mut description)?;
        }
        let target = string(&target);
        let args = string(&args);
        let description = string(&description);
        #[cfg(test)]
        eprintln!("Shortcut stream: target {target:?}, wanted {exe:?}, args {args:?}, description {description:?}");
        if Path::new(&target) != exe {
            return Ok(None);
        }
        if args.is_empty() {
            return Ok(Some(Entry::Launcher));
        }
        if args != ARG || description != PLAY {
            return Ok(None);
        }
        let mut folder = [0; 32768];
        let mut icon = [0; 32768];
        let mut index = -1;
        // SAFETY: read only the loaded link, with live output buffers.
        unsafe {
            link.GetWorkingDirectory(&mut folder)?;
            link.GetIconLocation(&mut icon, &mut index)?;
            let flags = link.cast::<IShellLinkDataList>()?.GetFlags()?;
            let id = link
                .cast::<IPropertyStore>()?
                .GetValue(&PKEY_AppUserModel_ID)?;
            let id = id.to_string();
            let folder = string(&folder);
            let icon = string(&icon);
            let hotkey = link.GetHotkey()?;
            let show = link.GetShowCmd()?;
            #[cfg(test)]
            eprintln!("Shortcut stream: id {id:?}, folder {folder:?}, icon {icon:?}, index {index}, flags {flags:#x}, hotkey {hotkey}, show {show:?}");
            Ok((id == APP_ID
                && Path::new(&icon) == exe
                && index == 0
                && Some(Path::new(&folder)) == exe.parent()
                && hotkey == 0
                && show == SW_SHOWNORMAL
                && flags & SLDF_RUNAS_USER.0 as u32 == 0)
                .then_some(Entry::QuickPlay))
        }
    })
}

pub(crate) fn remove(
    path: &Path,
    exe: &Path,
    original: &same_file::Handle,
    before_delete: impl FnOnce(),
) -> Result<()> {
    // Pin the actual entry against writes and renames. A replacement never
    // needs moving back, even when it has read-only attributes or hard links.
    let file = File::options()
        .access_mode((DELETE | FILE_GENERIC_READ).0)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .context("Opening the desktop shortcut for removal")?;
    let pinned = same_file::Handle::from_file(file)?;
    ensure!(
        &pinned == original
            && pinned.as_file().metadata()?.is_file()
            && inspect_file(pinned.as_file(), exe)? == Some(Entry::QuickPlay),
        "The desktop shortcut changed. The file was kept."
    );
    before_delete();
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the handle and disposition remain valid through this call.
    unsafe {
        SetFileInformationByHandle(
            HANDLE(pinned.as_file().as_raw_handle()),
            FileDispositionInfo,
            std::ptr::from_ref(&disposition).cast(),
            std::mem::size_of_val(&disposition) as u32,
        )
    }
    .context("Removing the desktop shortcut")
}

pub(crate) fn write(path: &Path, exe: &Path, entry: Entry) -> Result<()> {
    let dir = HSTRING::from(exe.parent().unwrap());
    let target = HSTRING::from(exe);
    with_link(|link, file| {
        // SAFETY: all inputs are owned, NUL-terminated UTF-16 strings.
        unsafe {
            link.SetPath(&target)?;
            link.SetWorkingDirectory(&dir)?;
            link.SetIconLocation(&target, 0)?;
            if entry != Entry::Launcher {
                link.SetArguments(&HSTRING::from(ARG))?;
                link.SetDescription(&HSTRING::from(PLAY))?;
            }
            // Use VT_LPWSTR, the canonical type for System.AppUserModel.ID.
            let props = link.cast::<IPropertyStore>()?;
            let mut id = PROPVARIANT::default();
            PropVariantChangeType(
                &mut id,
                &PROPVARIANT::from(APP_ID),
                PVCHF_DEFAULT,
                VT_LPWSTR,
            )?;
            props.SetValue(&PKEY_AppUserModel_ID, &id)?;
            props.Commit()?;
            file.Save(&HSTRING::from(path), true)?;
        }
        Ok(())
    })
}

#[cfg(test)]
pub(crate) fn customize(path: &Path) -> Result<()> {
    with_link(|link, file| {
        // SAFETY: only the test fixture is loaded and saved.
        unsafe {
            file.Load(&HSTRING::from(path), STGM_READ)?;
            link.SetHotkey(0x0241)?;
            link.SetWorkingDirectory(&HSTRING::from(path.parent().unwrap()))?;
            link.SetIconLocation(&HSTRING::from(path), 2)?;
            let data = link.cast::<IShellLinkDataList>()?;
            data.SetFlags(data.GetFlags()? | SLDF_RUNAS_USER.0 as u32)?;
            file.Save(&HSTRING::from(path), true)?;
        }
        Ok(())
    })
}

#[test]
fn v085_shell_link_has_the_launcher_app_id_icon_and_working_directory() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("vodka-launcher.exe");
    std::fs::write(&exe, b"fixture").unwrap();
    let path = dir.path().join(NAME);
    write(&path, &exe, Entry::QuickPlay).unwrap();
    with_link(|link, file| {
        let mut folder = [0; 1024];
        let mut icon = [0; 1024];
        let mut index = -1;
        // SAFETY: the output buffers and index remain valid for each call.
        unsafe {
            file.Load(&HSTRING::from(path.as_path()), STGM_READ)?;
            let id = link
                .cast::<IPropertyStore>()?
                .GetValue(&PKEY_AppUserModel_ID)?;
            assert_eq!(id.to_string(), APP_ID);
            link.GetWorkingDirectory(&mut folder)?;
            link.GetIconLocation(&mut icon, &mut index)?;
        }
        assert_eq!(Path::new(&string(&folder)), dir.path());
        assert_eq!(Path::new(&string(&icon)), exe);
        assert_eq!(index, 0);
        Ok(())
    })
    .unwrap();
}
