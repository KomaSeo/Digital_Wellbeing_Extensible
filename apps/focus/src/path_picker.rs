//! Responsibility: Let the user pick a file or a folder with Windows' own chooser, for an
//! installer that asks for a path (`system_care::relay`).
//!
//! The Focus app runs with the user's own rights (it starts from the Run key at logon), so
//! whatever the user does inside this chooser (open, delete, run) they could do in Explorer
//! anyway. Only the chosen path goes to the service, which types it into the installer's own
//! chooser.

/// Can this system show the chooser?
pub const AVAILABLE: bool = cfg!(windows);

/// Ask for a folder (`folder`) or a file; the path chosen, or `None` when cancelled.
#[cfg(windows)]
pub fn pick(folder: bool) -> Option<String> {
    use std::mem::{size_of, zeroed};
    use std::ptr::null_mut;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OPENFILENAMEW,
    };
    use windows_sys::Win32::UI::Shell::{
        SHBrowseForFolderW, SHGetPathFromIDListW, BIF_EDITBOX, BIF_RETURNONLYFSDIRS, BROWSEINFOW,
    };
    const MAX_PATH_CHARACTERS: usize = 1024;
    let mut path = vec![0u16; MAX_PATH_CHARACTERS];
    let to_text = |path: &[u16]| {
        let length = path
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(path.len());
        Some(String::from_utf16_lossy(&path[..length])).filter(|text| !text.is_empty())
    };
    // SAFETY: the buffers outlive the calls; the folder list returned is freed below.
    unsafe {
        if folder {
            let title: Vec<u16> = "설치 프로그램에 넘길 폴더를 고르세요"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let mut display_name = vec![0u16; MAX_PATH_CHARACTERS];
            let mut information: BROWSEINFOW = zeroed();
            information.pszDisplayName = display_name.as_mut_ptr();
            information.lpszTitle = title.as_ptr();
            information.ulFlags = BIF_RETURNONLYFSDIRS | BIF_EDITBOX;
            let chosen = SHBrowseForFolderW(&information);
            if chosen.is_null() {
                return None;
            }
            let found = SHGetPathFromIDListW(chosen, path.as_mut_ptr()) != 0;
            CoTaskMemFree(chosen as *const _);
            return if found { to_text(&path) } else { None };
        }
        let mut information: OPENFILENAMEW = zeroed();
        information.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        information.lpstrFile = path.as_mut_ptr();
        information.nMaxFile = path.len() as u32;
        information.Flags = OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR;
        information.hwndOwner = null_mut();
        if GetOpenFileNameW(&mut information) == 0 {
            return None;
        }
        to_text(&path)
    }
}

#[cfg(not(windows))]
pub fn pick(_folder: bool) -> Option<String> {
    None
}
