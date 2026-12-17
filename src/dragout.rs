//! Dragging files out of Files to the desktop, File Explorer or other programs.
//!
//! The page sees the mouse press, not this process: WebView2's window lives in its own browser process. So
//! when Windows' drag loop starts here, this thread never saw the button go down, and a drop source that
//! trusts the key state Windows passes in drops at once, on nothing. This one asks for the physical button
//! instead (GetAsyncKeyState), so the drag lasts until the button is really released.

#[cfg(windows)]
mod imp {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::core::{implement, BOOL, HRESULT, PCWSTR};
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::Foundation::{LPARAM, POINT, WPARAM, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, S_OK};
    use windows::Win32::System::Com::{CoTaskMemFree, IDataObject};
    use windows::Win32::System::Ole::{DoDragDrop, IDropSource, IDropSource_Impl, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};
    use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON, VK_RBUTTON};
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{IShellItemArray, SHCreateShellItemArrayFromIDLists, SHParseDisplayName, BHID_DataObject};
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetGUIThreadInfo, GetSystemMetrics, PostMessageW, GUITHREADINFO, SM_SWAPBUTTON, WM_LBUTTONUP};

    #[implement(IDropSource)]
    struct Source {
        /// The button state seen at least once as down (a drag that starts after a very quick release is cancelled).
        seen_down: std::cell::Cell<bool>,
    }

    fn physical_left_down() -> bool {
        // GetAsyncKeyState reads the physical buttons; with swapped buttons the "left" one is VK_RBUTTON.
        let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
        let vk = if swapped { VK_RBUTTON } else { VK_LBUTTON };
        (unsafe { GetAsyncKeyState(i32::from(vk.0)) } as u16 & 0x8000) != 0
    }

    impl IDropSource_Impl for Source_Impl {
        fn QueryContinueDrag(&self, escape: BOOL, _keys: MODIFIERKEYS_FLAGS) -> HRESULT {
            if escape.as_bool() || (unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE.0)) } as u16 & 0x8000) != 0 {
                return DRAGDROP_S_CANCEL;
            }
            if physical_left_down() {
                self.seen_down.set(true);
                return S_OK;
            }
            if self.seen_down.get() { DRAGDROP_S_DROP } else { DRAGDROP_S_CANCEL }
        }

        fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
            DRAGDROP_S_USEDEFAULTCURSORS
        }
    }

    /// The shell's own data object for these files (the same one File Explorer drags): works for the desktop,
    /// Explorer, mail and browser uploads, also for files on network drives.
    fn data_object(paths: &[PathBuf]) -> Result<IDataObject, String> {
        struct Pidls(Vec<*mut ITEMIDLIST>);
        impl Drop for Pidls {
            fn drop(&mut self) {
                for p in &self.0 {
                    unsafe { CoTaskMemFree(Some(p.cast_const().cast())) };
                }
            }
        }
        let mut pidls = Pidls(Vec::with_capacity(paths.len()));
        for p in paths {
            let w: Vec<u16> = p.as_os_str().to_string_lossy().encode_utf16().chain(Some(0)).collect();
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            unsafe { SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None) }.map_err(|e| format!("{}: {}", p.display(), e.message()))?;
            pidls.0.push(pidl);
        }
        let list: Vec<*const ITEMIDLIST> = pidls.0.iter().map(|p| p.cast_const()).collect();
        let arr: IShellItemArray = unsafe { SHCreateShellItemArrayFromIDLists(&list) }.map_err(|e| e.message())?;
        unsafe { arr.BindToHandler::<_, IDataObject>(None, &BHID_DataObject) }.map_err(|e| e.message())
    }

    /// Runs Windows' drag loop on the UI thread (OLE is set up there) until the button is released.
    pub fn drag(paths: Vec<PathBuf>) -> Result<(), String> {
        // Let go before the drag got here: nothing to drop.
        if paths.is_empty() || !physical_left_down() {
            return Ok(());
        }
        run(&data_object(&paths)?)
    }

    fn run(data: &IDataObject) -> Result<(), String> {
        let source: IDropSource = Source { seen_down: std::cell::Cell::new(false) }.into();
        let mut effect = DROPEFFECT::default();
        // The drag loop only asks the source on mouse or key messages, and the release can go to WebView2's
        // process instead of ours. So once the button is up, a posted release wakes the loop.
        let over = AtomicBool::new(false);
        let ui_thread = unsafe { GetCurrentThreadId() };
        std::thread::scope(|s| {
            s.spawn(|| {
                while !over.load(Ordering::Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    if !physical_left_down() && !over.load(Ordering::Relaxed) {
                        nudge(ui_thread);
                    }
                }
            });
            let r = unsafe { DoDragDrop(data, &source, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK, &mut effect) };
            over.store(true, Ordering::Relaxed);
            r.ok().map_err(|e| e.message())
        })
    }

    /// Posts a button release to the window OLE captures the mouse with, which makes the loop ask the source.
    fn nudge(ui_thread: u32) {
        let mut info = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        unsafe {
            if GetGUIThreadInfo(ui_thread, &mut info).is_ok() && !info.hwndCapture.is_invalid() {
                let mut at = POINT::default();
                let _ = GetCursorPos(&mut at);
                let _ = ScreenToClient(info.hwndCapture, &mut at);
                let at = (at.y as u16 as isize) << 16 | at.x as u16 as isize;
                let _ = PostMessageW(Some(info.hwndCapture), WM_LBUTTONUP, WPARAM(0), LPARAM(at));
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};

        #[test]
        fn offers_dragged_files_as_a_file_list() {
            let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            let dir = std::env::temp_dir().join(format!("files-dragout-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let files = vec![dir.join("a b.txt"), dir.join("æøå.txt")];
            files.iter().for_each(|f| std::fs::write(f, "x").unwrap());
            let data = data_object(&files).unwrap();
            // 15 is CF_HDROP, the file list the desktop and other programs take.
            let want = FORMATETC { cfFormat: 15, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
            assert!(unsafe { data.QueryGetData(&want) }.is_ok());
            assert!(data_object(&[dir.join("gone.txt")]).is_err());
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn drag_ends_by_itself_when_the_button_is_up() {
            unsafe { windows::Win32::System::Ole::OleInitialize(None) }.unwrap();
            let f = std::env::temp_dir().join(format!("files-dragout-up-{}.txt", std::process::id()));
            std::fs::write(&f, "x").unwrap();
            let t = std::time::Instant::now();
            run(&data_object(&[f.clone()]).unwrap()).unwrap();
            assert!(t.elapsed() < std::time::Duration::from_secs(2), "took {:?}", t.elapsed());
            let _ = std::fs::remove_file(&f);
        }
    }
}

#[cfg(windows)]
pub use imp::drag;

#[cfg(not(windows))]
pub fn drag(_: Vec<std::path::PathBuf>) -> Result<(), String> {
    Ok(())
}
