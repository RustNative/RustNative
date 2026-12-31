//! Small FFI helpers shared across the Windows backend's services and
//! native window code: strings, text in global memory, the clipboard, and
//! COM apartments. Each wraps what would otherwise be the same `unsafe`
//! sequence at several call sites, behind a function or guard whose misuse
//! does not compile.

use std::fs::{File, Metadata, OpenOptions};
use std::marker::PhantomData;
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::Path;

use windows_sys::Win32::Foundation::{
    GENERIC_WRITE, GlobalFree, HGLOBAL, HWND, RPC_E_CHANGED_MODE,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_DELETE_ON_CLOSE,
};
use windows_sys::Win32::System::Com::{
    COINIT, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE};

/// `CF_UNICODETEXT`.
const CF_UNICODETEXT: u32 = 13;

/// Encodes `value` as a NUL-terminated UTF-16 buffer, the shape almost every
/// Win32 string-in string-out API expects.
pub(crate) fn wide_string(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `label` for a menu, a button or a tab, where `&` underlines the next
/// letter: each `&` is doubled, so it is shown (L6-F29, L6-F75).
pub(crate) fn menu_label(label: &str) -> Vec<u16> {
    wide_string(&label.replace('&', "&&"))
}

/// What `read` makes of the bytes in `memory`, all there are and no more.
/// `None` when it cannot be locked.
///
/// # Safety
///
/// `memory` must be a global memory handle that stays allocated during the
/// call.
pub(crate) unsafe fn global_bytes<R>(memory: HGLOBAL, read: impl FnOnce(&[u8]) -> R) -> Option<R> {
    // SAFETY: a live handle, by this function's contract. The block is
    // locked while it is lent, and `GlobalSize` says how many bytes it
    // holds. Unlocking pairs the one lock.
    unsafe {
        let start = GlobalLock(memory).cast::<u8>();
        if start.is_null() {
            return None;
        }
        let answer = read(std::slice::from_raw_parts(start, GlobalSize(memory)));
        GlobalUnlock(memory);
        Some(answer)
    }
}

/// The UTF-16 text in `block`, up to its first NUL or the block's end,
/// whichever comes first: whoever made the block may not have terminated it
/// (`L6-F17`, `L6-F24`).
pub(crate) fn text_in(block: &[u8]) -> String {
    let units = block.as_chunks::<2>().0.iter().map(|unit| u16::from_ne_bytes([unit[0], unit[1]]));
    let text: Vec<u16> = units.take_while(|unit| *unit != 0).collect();
    String::from_utf16_lossy(&text)
}

/// The file at `path`, made if it is not there, open for this caller alone:
/// refused while another has it, and deleted by Windows once it is closed,
/// also by the end of the process.
pub(crate) fn open_until_closed(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .access_mode(GENERIC_WRITE | DELETE)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(path)
}

/// Whether Windows removes what `metadata` is of as a folder: also a link to
/// one and a junction, which [`Metadata::is_dir`] says are none.
pub(crate) fn has_directory_attribute(metadata: &Metadata) -> bool {
    metadata.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0
}

/// A block of movable global memory, freed when dropped unless
/// [`Self::release`]d.
pub(crate) struct GlobalMemory(HGLOBAL);

impl GlobalMemory {
    /// A block holding `units`.
    pub(crate) fn holding(units: &[u16]) -> std::io::Result<Self> {
        // SAFETY: a documented flag and a byte count; null is failure.
        let memory = Self(unsafe { GlobalAlloc(GMEM_MOVEABLE, size_of_val(units).max(1)) });
        if memory.0.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: the block was just allocated for `units.len()` units and
        // is locked while they are copied in; nothing overlaps it.
        unsafe {
            let start = GlobalLock(memory.0).cast::<u16>();
            if start.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            std::ptr::copy_nonoverlapping(units.as_ptr(), start, units.len());
            GlobalUnlock(memory.0);
        }
        Ok(memory)
    }

    /// The handle, still owned by this value.
    pub(crate) fn handle(&self) -> HGLOBAL {
        self.0
    }

    /// Gives up ownership: whoever took the handle frees it.
    pub(crate) fn release(self) {
        std::mem::forget(self);
    }
}

impl Drop for GlobalMemory {
    fn drop(&mut self) {
        // SAFETY: a block this value owns, freed once; freeing null (an
        // allocation that failed) does nothing.
        unsafe { GlobalFree(self.0) };
    }
}

/// The system clipboard, open on this thread until dropped.
///
/// Opened for a window of its own, never for none: Windows refuses a second
/// open for another window, but not one that names no window either, on
/// another thread of the same process. The first of those two to close then
/// closed it for both, while the other still read.
pub(crate) struct Clipboard {
    /// Destroyed after the clipboard is closed. What was written is given to
    /// the system at once, so it outlives its owner.
    _owner: OwnerWindow,
}

/// A message-only window that has the clipboard open, destroyed on drop, on
/// the thread that made it (a window handle is not `Send`).
struct OwnerWindow(HWND);

impl OwnerWindow {
    fn create() -> std::io::Result<Self> {
        let class = wide_string("STATIC");
        // SAFETY: `STATIC` is a predefined system class; `class` is a
        // NUL-terminated wide string that outlives the call; `HWND_MESSAGE`
        // makes this a message-only window with no on-screen presence; a
        // null return is the documented failure signal, checked below.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if hwnd.is_null() { Err(std::io::Error::last_os_error()) } else { Ok(Self(hwnd)) }
    }
}

impl Drop for OwnerWindow {
    fn drop(&mut self) {
        // SAFETY: the window `create` made on this thread, destroyed once.
        unsafe { DestroyWindow(self.0) };
    }
}

impl Clipboard {
    /// How often, and how far apart in milliseconds, [`Self::open`] tries:
    /// another process holds the clipboard for one read or write, so for
    /// less than the 100 ms this waits in all.
    const TRIES: u32 = 10;
    const PAUSE_MS: u64 = 10;

    /// Opens the clipboard, waiting briefly while another process, or
    /// another thread of this one, holds it (L6-F75).
    pub(crate) fn open() -> std::io::Result<Self> {
        let owner = OwnerWindow::create()?;
        let mut tries = 1;
        loop {
            // SAFETY: a live window of this thread.
            if unsafe { OpenClipboard(owner.0) } != 0 {
                return Ok(Self { _owner: owner });
            }
            let busy = std::io::Error::last_os_error();
            if tries == Self::TRIES {
                return Err(busy);
            }
            tries += 1;
            std::thread::sleep(std::time::Duration::from_millis(Self::PAUSE_MS));
        }
    }

    /// The plain text of the clipboard that is open, or `None` when it holds
    /// none. Text that is there and cannot be had is an error, not none.
    pub(crate) fn text(_open: &Self) -> std::io::Result<Option<String>> {
        // SAFETY: the clipboard is open on this thread; the handle it
        // returns belongs to it and stays allocated until it closes.
        unsafe {
            if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
                return Ok(None);
            }
            let memory = GetClipboardData(CF_UNICODETEXT);
            if memory.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            global_bytes(memory, text_in).map(Some).ok_or_else(std::io::Error::last_os_error)
        }
    }

    /// Replaces what the open clipboard holds with `text`. It is open for a
    /// window, without which `SetClipboardData` fails, as documented.
    pub(crate) fn set_text(_open: &Self, text: &str) -> std::io::Result<()> {
        let memory = GlobalMemory::holding(&wide_string(text))?;
        // SAFETY: the clipboard is open on this thread, and `memory` holds
        // NUL-terminated UTF-16. Once accepted it is the system's to free;
        // refused, it stays `memory`'s.
        let set = unsafe {
            EmptyClipboard() != 0 && !SetClipboardData(CF_UNICODETEXT, memory.handle()).is_null()
        };
        if !set {
            return Err(std::io::Error::last_os_error());
        }
        memory.release();
        Ok(())
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: pairs the successful `OpenClipboard`, on its thread (this
        // type is not `Send`).
        unsafe { CloseClipboard() };
    }
}

/// This thread's membership of a COM apartment. Leaving is this value's
/// `Drop`, so every entry is paired, on the thread that entered (the type is
/// not `Send`), and after every COM pointer declared after it (`L6-F19`,
/// plan task 6.4).
pub(crate) struct Apartment {
    /// What undoes the entry; `None` when there is nothing to undo.
    leave: Option<Leave>,
    _thread: PhantomData<*const ()>,
}

/// The call that pairs an entry.
#[derive(Clone, Copy)]
enum Leave {
    /// `CoUninitialize`, for `CoInitializeEx`.
    Com,
    /// `OleUninitialize`, for `OleInitialize`.
    Ole,
}

impl Apartment {
    fn enter(model: COINIT) -> Result<Self, i32> {
        // SAFETY: the reserved pointer is null, as required, and `model` a
        // documented constant. `S_OK` and `S_FALSE` alike must be paired.
        let entered =
            unsafe { CoInitializeEx(std::ptr::null(), u32::try_from(model).unwrap_or_default()) };
        if entered < 0 {
            return Err(entered);
        }
        Ok(Self { leave: Some(Leave::Com), _thread: PhantomData })
    }

    /// A single-threaded apartment, or the `HRESULT` that refused it.
    pub(crate) fn single_threaded() -> Result<Self, i32> {
        Self::enter(COINIT_APARTMENTTHREADED)
    }

    /// COM for free-threaded objects: the multithreaded apartment, or the
    /// one this thread is already in.
    pub(crate) fn any() -> Result<Self, i32> {
        match Self::enter(COINIT_MULTITHREADED) {
            // The thread is already in the other kind of apartment.
            Err(RPC_E_CHANGED_MODE) => Ok(Self { leave: None, _thread: PhantomData }),
            entered => entered,
        }
    }

    /// OLE on this thread: a single-threaded apartment that can also drag
    /// and drop.
    pub(crate) fn ole() -> Result<Self, i32> {
        // SAFETY: a null reserved pointer is the documented argument.
        unsafe { windows::Win32::System::Ole::OleInitialize(None) }
            .map_err(|error| error.code().0)?;
        Ok(Self { leave: Some(Leave::Ole), _thread: PhantomData })
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        match self.leave {
            // SAFETY: pairs the entry this value stands for, once, on the
            // same thread (this type is not `Send`).
            Some(Leave::Com) => unsafe { CoUninitialize() },
            // SAFETY: as above.
            Some(Leave::Ole) => unsafe { windows::Win32::System::Ole::OleUninitialize() },
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use rustnative_core::ServiceError;
    use rustnative_data::ImageDecoder;
    use windows::Win32::System::Com::{CoRegisterInitializeSpy, IInitializeSpy};

    use super::*;
    use crate::services::data::WicDecoder;

    /// Whether this thread is in an apartment it entered itself (another
    /// thread's multithreaded apartment includes every other thread
    /// implicitly, which does not count).
    fn in_an_apartment() -> bool {
        use windows_sys::Win32::System::Com::{APTTYPEQUALIFIER_IMPLICIT_MTA, CoGetApartmentType};
        let (mut kind, mut qualifier) = (0, 0);
        // SAFETY: two writable out-values.
        let answer = unsafe { CoGetApartmentType(&raw mut kind, &raw mut qualifier) };
        answer >= 0 && qualifier != APTTYPEQUALIFIER_IMPLICIT_MTA
    }

    // L6-F17, L6-F24: a block filled to its end with no NUL, as another
    // process may hand over.
    #[test]
    fn text_in_global_memory_ends_with_its_block() {
        let read = |units: &[u16]| {
            let memory = GlobalMemory::holding(units).unwrap();
            // SAFETY: a live block this test owns.
            let size = unsafe { GlobalSize(memory.handle()) } / size_of::<u16>();
            // SAFETY: as above.
            (unsafe { global_bytes(memory.handle(), text_in) }.unwrap(), size)
        };
        let unterminated = vec![u16::from(b'x'); 4096];
        let (text, size) = read(&unterminated);
        assert!(text.encode_utf16().count() <= size, "read past the block");
        assert!(text.starts_with(&"x".repeat(4096)));
        assert_eq!(read(&[u16::from(b'a'), 0, u16::from(b'b')]).0, "a", "it ends at the NUL");
        assert_eq!(read(&[0]).0, "");
    }

    // L6-F29, L6-F75
    #[test]
    fn a_menu_label_shows_its_ampersands() {
        assert_eq!(menu_label("Tom & Jerry"), wide_string("Tom && Jerry"));
        assert_eq!(menu_label("Save"), wide_string("Save"));
    }

    use spy::Leaving;

    #[allow(
        clippy::ref_as_ptr,
        clippy::inline_always,
        reason = "`windows::core::implement` generates this module's COM plumbing"
    )]
    mod spy {
        use windows::Win32::System::Com::{IInitializeSpy, IInitializeSpy_Impl};

        /// Sends how many entries of its thread are left after each exit.
        #[windows::core::implement(IInitializeSpy)]
        pub(super) struct Leaving(pub(super) std::sync::mpsc::Sender<u32>);

        impl IInitializeSpy_Impl for Leaving_Impl {
            fn PreInitialize(&self, _: u32, _: u32) -> windows::core::Result<()> {
                Ok(())
            }
            fn PostInitialize(
                &self,
                entered: windows::core::HRESULT,
                _: u32,
                _: u32,
            ) -> windows::core::Result<()> {
                // What this answers is what the caller of `CoInitializeEx` gets.
                entered.ok()
            }
            fn PreUninitialize(&self, _: u32) -> windows::core::Result<()> {
                Ok(())
            }
            fn PostUninitialize(&self, left: u32) -> windows::core::Result<()> {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a test that is over does not listen"
                )]
                let _ = self.0.send(left);
                Ok(())
            }
        }
    }

    // Plan task 6.4: the test below enters on threads of its own; this one
    // goes in as the file dialogs do, on the thread they are shown on.
    #[test]
    fn the_thread_of_a_file_dialog_leaves_com_however_the_dialog_ends() {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        for (name, end) in [
            ("shown", (|| Ok(())) as fn() -> Result<(), ServiceError>),
            ("refused", || Err(ServiceError::new("no such folder"))),
            ("panicked", || panic!("a dialog that panics, as this test asks")),
        ] {
            let (sender, exits) = std::sync::mpsc::channel();
            let shown = runtime.block_on(crate::services::run_sta(move || {
                assert!(in_an_apartment(), "{name}: a dialog needs COM");
                let spy: IInitializeSpy = Leaving(sender).into();
                // SAFETY: this thread is in COM. The spy is never revoked: it
                // is to see the thread leave, which ends it.
                unsafe { CoRegisterInitializeSpy(&spy) }.unwrap();
                end()
            }));
            assert_eq!(shown.is_ok(), name == "shown", "{name}: {shown:?}");
            let exits: Vec<u32> = exits.try_iter().collect();
            assert_eq!(exits, [0], "{name}: left once, and nothing is left entered");
        }
    }

    // Plan task 6.4: the decoder runs on whichever thread the executor has,
    // the window's among them.
    #[test]
    fn a_decoder_leaves_com_as_it_found_it() {
        type Around = fn() -> Option<Apartment>;
        let threads: [(&str, Around); 3] = [
            ("a thread outside COM", || None),
            ("the window's thread", || Apartment::ole().ok()),
            ("a thread of a dialog", || Apartment::single_threaded().ok()),
        ];
        for (name, around) in threads {
            std::thread::spawn(move || {
                let around = around();
                let before = in_an_apartment();
                assert_eq!(before, around.is_some(), "{name}");
                let bmp = crate::services::data::tests::bmp();
                assert_eq!(WicDecoder.dimensions(&bmp), Some((4, 2)), "{name}: read");
                assert_eq!(in_an_apartment(), before, "{name}: after the size");
                assert!(WicDecoder.decode(&bmp, Some((2, 2))).is_ok(), "{name}: decoded");
                assert_eq!(in_an_apartment(), before, "{name}: after a picture");
                assert!(WicDecoder.decode(b"not an image", None).is_err());
                assert_eq!(in_an_apartment(), before, "{name}: after no picture");
                drop(around);
                assert!(!in_an_apartment(), "{name}: something is still entered");
            })
            .join()
            .unwrap();
        }
    }

    // Plan task 6.4: every way a thread of this backend enters COM leaves
    // it again.
    #[test]
    fn every_com_apartment_entered_is_left() {
        type Enter = fn() -> Result<Apartment, i32>;
        let ways: [(&str, Enter); 3] = [
            ("the UI thread (OLE)", Apartment::ole),
            ("a dialog thread", Apartment::single_threaded),
            ("a decoding thread", Apartment::any),
        ];
        for (name, enter) in ways {
            std::thread::spawn(move || {
                let outer = enter().unwrap();
                assert!(in_an_apartment(), "{name}: entered");
                // Entered again inside, as a decode on the UI thread is.
                drop(Apartment::any().unwrap());
                assert!(in_an_apartment(), "{name}: the inner exit ended the outer stay");
                drop(outer);
                assert!(!in_an_apartment(), "{name}: still in the apartment after leaving");
            })
            .join()
            .unwrap();
        }
    }
}
