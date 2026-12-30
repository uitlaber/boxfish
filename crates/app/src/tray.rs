//! What only Windows has for a window that hides instead of closing: the icon
//! by the clock with its menu, showing and hiding the window, and the way a
//! second start finds the first one and leaves it the only one.
//!
//! The icon belongs to a window of its own, never shown. It is top-level, not
//! message-only, so that it hears Explorer start again and the screens change.

use crate::{
    menu_bar::{Entry, Pick},
    single::{Answer, Claim, patience, settle},
};
use futures::channel::mpsc::UnboundedSender;
use gpui_kit::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
    rc::Rc,
};
use windows_sys::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND,
            LPARAM, LRESULT, RECT, WPARAM,
        },
        Graphics::Gdi::*,
        System::{LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
        UI::{
            HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi},
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
    w,
};

actions!(boxfish, [Quit]);

/// The class of the window the icon belongs to.
const CLASS: *const u16 = w!("BoxfishTray");

/// What the shell sends about the icon.
const FROM_ICON: u32 = WM_APP + 1;

/// What a second start asks of the first: bring the window to the person.
/// The answer is 1 when it will.
const SHOW: u32 = WM_APP + 2;

/// Space or Enter on the icon; `windows-sys` has only the parts of it.
const KEYED: u32 = NIN_SELECT | NINF_KEY;

thread_local! {
    /// The window while it is hidden, for the answer to a second start.
    static HIDDEN: Cell<HWND> = const { Cell::new(null_mut()) };
}

/// The window is hidden by the close button, or about to be: dropping this
/// calls that off.
pub struct Away(#[allow(dead_code)] Task<()>);

impl Global for Away {}

fn native(window: &Window) -> Option<HWND> {
    // The test platform has no window of the system.
    if cfg!(test) {
        return None;
    }
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as HWND),
        _ => None,
    }
}

/// Takes the window off the screen and off the taskbar; nothing in it stops.
/// `then` runs once it is gone.
pub fn hide(window: &Window, cx: &mut App, then: impl FnOnce(&mut App) + 'static) {
    let native = native(window);
    // Later, because Windows calls GPUI back while the window goes.
    let task = cx.spawn(async move |cx| {
        if let Some(native) = native {
            HIDDEN.set(native);
            // SAFETY: a window of this thread.
            unsafe { ShowWindowAsync(native, SW_HIDE) };
        }
        cx.update(then);
    });
    cx.set_global(Away(task));
}

/// Brings the window to the person, out of hiding or off the taskbar.
pub fn bring_forward(window: &Window, cx: &mut App) {
    if cx.has_global::<Away>() {
        cx.remove_global::<Away>();
    }
    HIDDEN.set(null_mut());
    if let Some(native) = native(window) {
        // SAFETY: a window of this thread.
        unsafe {
            if IsIconic(native) != 0 {
                ShowWindowAsync(native, SW_RESTORE);
            } else if IsWindowVisible(native) == 0 {
                ShowWindowAsync(native, SW_SHOW);
            }
        }
    }
    cx.activate(true);
    window.activate_window();
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// The name of the icon's window: one for each folder of data, so that a
/// Boxfish kept apart by `BOXFISH_DATA_DIR` answers only for itself.
fn name_of_this_one() -> Option<Vec<u16>> {
    let dir = boxfish_core::store::default_dir().ok()?;
    let dir = std::path::absolute(&dir).unwrap_or(dir);
    Some(wide(&format!("Boxfish {}", dir.display()).to_lowercase()))
}

/// Held for as long as a Boxfish runs: it says to the next start that one with
/// this data is there, also before it has a window.
pub struct Only(HANDLE);

impl Only {
    /// `None` when another process holds the name.
    fn take(name: &[u16]) -> Option<Self> {
        // SAFETY: the name ends with zero and lives through the call.
        unsafe {
            let handle = CreateMutexW(null(), 0, name.as_ptr());
            let error = GetLastError();
            if handle.is_null() {
                // Made by a Boxfish run as administrator; any other trouble
                // must not keep the person from their program.
                return (error != ERROR_ACCESS_DENIED).then_some(Self(null_mut()));
            }
            if error == ERROR_ALREADY_EXISTS {
                CloseHandle(handle);
                return None;
            }
            Some(Self(handle))
        }
    }
}

impl Drop for Only {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: made by `take` and closed once.
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// The name of what [`Only`] holds, one for each folder of data.
fn claim_name(window: &[u16]) -> Vec<u16> {
    // FNV-1a: a folder may be longer than a name can be.
    let hash = window.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, unit| {
        (hash ^ u64::from(*unit)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    wide(&format!("Local\\Boxfish-{hash:016x}"))
}

/// Finds out whether this start is the only one with its data, and brings
/// the other one forward when it is not.
pub fn claim() -> Claim<Only> {
    let Some(name) = name_of_this_one() else {
        // Without a folder of data there is nothing two could share.
        return Claim::First(Only(null_mut()));
    };
    let mutex = claim_name(&name);
    settle(|| Only::take(&mutex), || ask(&name), patience())
}

/// Asks every window with this name to bring its Boxfish forward.
fn ask(name: &[u16]) -> Answer {
    let mut after = null_mut();
    let mut answered = Answer::NotThere;
    loop {
        // SAFETY: the strings end with zero and live through the calls.
        unsafe {
            let other = FindWindowExW(null_mut(), after, CLASS, name.as_ptr());
            if other.is_null() {
                return answered;
            }
            let mut process = 0;
            GetWindowThreadProcessId(other, &mut process);
            // The one asked may not come forward by itself.
            AllowSetForegroundWindow(process);
            let mut answer = 0;
            let sent = SendMessageTimeoutW(other, SHOW, 0, 0, SMTO_ABORTIFHUNG, 3000, &mut answer);
            if sent != 0 && answer == 1 {
                return Answer::Came;
            }
            if sent == 0 {
                answered = Answer::Silent;
            }
            after = other;
        }
    }
}

/// Says why no window opens.
pub fn say_stuck() {
    let text = wide(t!(
        "Boxfish уже запущен, но не отвечает. Подожди немного; если окно так и не появится, \
         заверши его в диспетчере задач и запусти снова."
    ));
    // SAFETY: the strings end with zero and live through the call.
    unsafe {
        MessageBoxW(
            null_mut(),
            text.as_ptr(),
            w!("Boxfish"),
            MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND,
        );
    }
}

/// What the window of the icon works with. It is on the main thread alone.
struct State {
    window: HWND,
    picks: UnboundedSender<Pick>,
    /// The menu of now; it is built from this when asked for.
    entries: RefCell<Vec<Entry>>,
    waiting: Cell<usize>,
    tip: RefCell<String>,
    picture: Cell<HICON>,
    size: Cell<i32>,
    /// The shell took the icon.
    added: Cell<bool>,
    /// The message Explorer sends once it has started again.
    taskbar_created: u32,
    menu_open: Cell<bool>,
}

/// The icon by the clock, gone when dropped.
pub struct Icon(Rc<State>);

impl Icon {
    pub fn new(picks: UnboundedSender<Pick>) -> Option<Self> {
        let name = name_of_this_one()?;
        // SAFETY: the class and the window are given what they ask for; the
        // strings end with zero and live through the calls.
        let window = unsafe {
            let instance = GetModuleHandleW(null());
            let class = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: instance,
                lpszClassName: CLASS,
                ..std::mem::zeroed()
            };
            // Fails harmlessly when the class is there already.
            RegisterClassW(&class);
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                CLASS,
                name.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                null(),
            )
        };
        if window.is_null() {
            eprintln!("the icon by the clock: its window was not made");
            return None;
        }
        // SAFETY: the string ends with zero; the window was just made.
        let taskbar_created = unsafe {
            let message = RegisterWindowMessageW(w!("TaskbarCreated"));
            // Explorer is heard even by a Boxfish run as administrator, and
            // so is a second start.
            ChangeWindowMessageFilterEx(window, message, MSGFLT_ALLOW, null_mut());
            ChangeWindowMessageFilterEx(window, SHOW, MSGFLT_ALLOW, null_mut());
            message
        };
        let state = Rc::new(State {
            window,
            picks,
            entries: RefCell::default(),
            waiting: Cell::new(0),
            tip: RefCell::new("Boxfish".into()),
            picture: Cell::new(null_mut()),
            size: Cell::new(0),
            added: Cell::new(false),
            taskbar_created,
            menu_open: Cell::new(false),
        });
        // SAFETY: the window keeps one count of the state until `drop`.
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, Rc::into_raw(state.clone()) as isize) };
        state.draw();
        state.add();
        Some(Self(state))
    }

    /// Whether the icon is there now, so that a hidden window can be found.
    pub fn stands(&self) -> bool {
        self.0.added.get() && self.0.tell_shell(NIM_MODIFY)
    }

    pub fn change(&self, _old: &[Entry], new: &[Entry]) {
        *self.0.entries.borrow_mut() = new.to_vec();
    }

    pub fn show_waiting(&self, waiting: usize, name: &str) {
        self.0.waiting.set(waiting);
        *self.0.tip.borrow_mut() = name.to_string();
        self.0.draw();
        self.0.tell_shell(NIM_MODIFY);
    }
}

impl Drop for Icon {
    fn drop(&mut self) {
        let state = &self.0;
        state.tell_shell(NIM_DELETE);
        state.added.set(false);
        // SAFETY: the window and the picture are ours, and the count taken in
        // `new` is given back once.
        unsafe {
            let kept = SetWindowLongPtrW(state.window, GWLP_USERDATA, 0) as *const State;
            DestroyWindow(state.window);
            if !kept.is_null() {
                drop(Rc::from_raw(kept));
            }
            DestroyIcon(state.picture.get());
        }
    }
}

impl State {
    fn data(&self) -> NOTIFYICONDATAW {
        // SAFETY: a struct of numbers and arrays, for which zero is a value.
        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = self.window;
        data.uID = 1;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = FROM_ICON;
        data.hIcon = self.picture.get();
        let room = data.szTip.len() - 1;
        for (to, unit) in data.szTip[..room]
            .iter_mut()
            .zip(self.tip.borrow().encode_utf16())
        {
            *to = unit;
        }
        data
    }

    fn tell_shell(&self, what: NOTIFY_ICON_MESSAGE) -> bool {
        // SAFETY: the data is filled in and lives through the call.
        unsafe { Shell_NotifyIconW(what, &self.data()) != 0 }
    }

    fn add(&self) {
        // The shell may still hold the icon, after a change of scale.
        let added = self.tell_shell(NIM_ADD) || self.tell_shell(NIM_MODIFY);
        self.added.set(added);
        if added {
            let mut data = self.data();
            data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            // SAFETY: as in `tell_shell`.
            unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) };
        } else {
            eprintln!("the icon by the clock was not taken");
        }
    }

    /// Draws the picture for the scale of the taskbar and the number of now.
    fn draw(&self) {
        let size = icon_size(self.window);
        self.size.set(size);
        let picture = picture(size, self.waiting.get());
        if picture.is_null() {
            return;
        }
        let old = self.picture.replace(picture);
        if !old.is_null() {
            // SAFETY: made by `picture`; the shell keeps a copy of its own.
            unsafe { DestroyIcon(old) };
        }
    }

    fn menu(&self, x: i32, y: i32) {
        if self.menu_open.replace(true) {
            return;
        }
        // A copy: the menu of now may change while this one is open.
        let entries = self.entries.borrow().clone();
        // SAFETY: the menu is made, shown and destroyed here; the strings live
        // through the calls that copy them.
        unsafe {
            let menu = native_menu(&entries);
            // Without it a click elsewhere would not put the menu away.
            SetForegroundWindow(self.window);
            let side = match GetSystemMetrics(SM_MENUDROPALIGNMENT) {
                0 => TPM_LEFTALIGN,
                _ => TPM_RIGHTALIGN,
            };
            let flags = side | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
            let picked = TrackPopupMenuEx(menu, flags, x, y, self.window, null());
            PostMessageW(self.window, WM_NULL, 0, 0);
            DestroyMenu(menu);
            let entry = usize::try_from(picked - 1).ok();
            match entry.and_then(|at| entries.get(at)) {
                Some(Entry::Item {
                    pick: Some(pick), ..
                }) => {
                    let _ = self.picks.unbounded_send(pick.clone());
                }
                // Put away by Esc: the keyboard goes back to the icon.
                _ if GetForegroundWindow() == self.window => {
                    self.tell_shell(NIM_SETFOCUS);
                }
                _ => {}
            }
        }
        self.menu_open.set(false);
    }
}

/// The menu of Windows for these entries. An item's number is its place plus
/// one: zero means that nothing was picked.
fn native_menu(entries: &[Entry]) -> HMENU {
    // SAFETY: the strings end with zero and are copied by the call.
    unsafe {
        let menu = CreatePopupMenu();
        for (at, entry) in entries.iter().enumerate() {
            match entry {
                Entry::Line => AppendMenuW(menu, MF_SEPARATOR, 0, null()),
                Entry::Item {
                    title,
                    checked,
                    pick,
                } => {
                    let mut flags = MF_STRING;
                    if *checked {
                        flags |= MF_CHECKED;
                    }
                    if pick.is_none() {
                        flags |= MF_GRAYED;
                    }
                    // A single `&` would underline the next letter instead.
                    let title = wide(&title.replace('&', "&&"));
                    AppendMenuW(menu, flags, at + 1, title.as_ptr())
                }
            };
        }
        menu
    }
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: what is kept there is a count of a `State`, or nothing. One more
    // is taken for the time of this call: the menu runs a loop of its own, in
    // which the icon may be dropped.
    let state = unsafe {
        let kept = GetWindowLongPtrW(window, GWLP_USERDATA) as *const State;
        if kept.is_null() {
            return DefWindowProcW(window, message, wparam, lparam);
        }
        Rc::increment_strong_count(kept);
        Rc::from_raw(kept)
    };
    match message {
        FROM_ICON => match (lparam as u32) & 0xffff {
            NIN_SELECT | KEYED => {
                let _ = state.picks.unbounded_send(Pick::Window);
            }
            WM_CONTEXTMENU => {
                let x = i32::from(wparam as u16 as i16);
                let y = i32::from((wparam >> 16) as u16 as i16);
                state.menu(x, y);
            }
            _ => {}
        },
        SHOW => {
            let hidden = HIDDEN.replace(null_mut());
            if !hidden.is_null() {
                // Here and now, so that the window comes even if the program
                // is busy.
                // SAFETY: the window of the program, on its thread.
                unsafe { ShowWindow(hidden, SW_SHOW) };
            }
            // The rest of coming forward: off the taskbar and in front.
            let _ = state.picks.unbounded_send(Pick::Window);
            return 1;
        }
        message if message == state.taskbar_created => {
            state.draw();
            state.add();
            // With no icon a hidden window would be lost.
            if !state.added.get() && !HIDDEN.get().is_null() {
                let _ = state.picks.unbounded_send(Pick::Window);
            }
        }
        WM_DPICHANGED | WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
            if icon_size(window) != state.size.get() {
                state.draw();
                state.tell_shell(NIM_MODIFY);
            }
        }
        // Signing out and shutting down are never held up.
        WM_ENDSESSION if wparam != 0 => {
            state.tell_shell(NIM_DELETE);
        }
        // Only `drop` takes this window away.
        WM_CLOSE => return 0,
        // SAFETY: the arguments as they came.
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
    0
}

/// The side of a small icon at the scale of the taskbar.
fn icon_size(own: HWND) -> i32 {
    // SAFETY: calls that only read; a missing taskbar is answered for.
    unsafe {
        let taskbar = FindWindowW(w!("Shell_TrayWnd"), null());
        let of = if taskbar.is_null() { own } else { taskbar };
        let dpi = match GetDpiForWindow(of) {
            0 => 96,
            dpi => dpi,
        };
        GetSystemMetricsForDpi(SM_CXSMICON, dpi)
    }
}

/// The logo at this size, with the number of waiting requests if there are any.
fn picture(size: i32, waiting: usize) -> HICON {
    // SAFETY: icon 1 of the program is the logo, see build.rs; a resource is
    // named by its number in place of a string.
    let logo = unsafe {
        let instance = GetModuleHandleW(null());
        LoadImageW(
            instance,
            std::ptr::without_provenance(1),
            IMAGE_ICON,
            size,
            size,
            LR_DEFAULTCOLOR,
        ) as HICON
    };
    if logo.is_null() || waiting == 0 {
        return logo;
    }
    let numbered = pixels_of(logo, size).and_then(|mut pixels| {
        add_number(&mut pixels, size as usize, &number(waiting))?;
        icon_of(&pixels, size)
    });
    match numbered {
        Some(numbered) => {
            // SAFETY: loaded above and not used again.
            unsafe { DestroyIcon(logo) };
            numbered
        }
        None => logo,
    }
}

/// Past nine only that there are more: a second digit would not be read.
fn number(waiting: usize) -> String {
    match waiting {
        0..=9 => waiting.to_string(),
        _ => "9+".to_string(),
    }
}

/// The header of a picture of 32 bits a pixel, the top row first.
fn header(width: i32, height: i32) -> BITMAPINFO {
    // SAFETY: a struct of numbers, for which zero is a value.
    let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
    info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = width;
    info.bmiHeader.biHeight = -height;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info
}

/// The pixels of an icon: blue, green, red and how much they cover.
fn pixels_of(icon: HICON, size: i32) -> Option<Vec<u8>> {
    let mut pixels = vec![0u8; (size * size * 4) as usize];
    // SAFETY: the buffer is as large as the header asks for, and the bitmaps
    // `GetIconInfo` hands over are deleted.
    unsafe {
        let mut parts: ICONINFO = std::mem::zeroed();
        if GetIconInfo(icon, &mut parts) == 0 {
            return None;
        }
        let dc = CreateCompatibleDC(null_mut());
        let mut info = header(size, size);
        let rows = GetDIBits(
            dc,
            parts.hbmColor,
            0,
            size as u32,
            pixels.as_mut_ptr().cast(),
            &mut info,
            DIB_RGB_COLORS,
        );
        DeleteDC(dc);
        DeleteObject(parts.hbmColor);
        DeleteObject(parts.hbmMask);
        (rows == size).then_some(pixels)
    }
}

/// A picture GDI draws on, and its pixels.
fn canvas(width: i32, height: i32) -> Option<(HBITMAP, &'static mut [u8])> {
    let mut bits = null_mut();
    // SAFETY: the section is as large as the header says; the slice is used
    // only while the bitmap lives.
    unsafe {
        let info = header(width, height);
        let bitmap = CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if bitmap.is_null() || bits.is_null() {
            return None;
        }
        let pixels = std::slice::from_raw_parts_mut(bits.cast(), (width * height * 4) as usize);
        Some((bitmap, pixels))
    }
}

fn icon_of(pixels: &[u8], size: i32) -> Option<HICON> {
    let (color, to) = canvas(size, size)?;
    to.copy_from_slice(pixels);
    // SAFETY: both bitmaps live through the call, which copies them.
    unsafe {
        let stride = (size as usize).div_ceil(16) * 2;
        let nothing = vec![0u8; stride * size as usize];
        let mask = CreateBitmap(size, size, 1, 1, nothing.as_ptr().cast());
        let parts = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&parts);
        DeleteObject(mask);
        DeleteObject(color);
        (!icon.is_null()).then_some(icon)
    }
}

/// How much of each pixel the text covers, cut to the ink: width, height, rows.
fn inked(text: &str, height: i32) -> Option<(usize, usize, Vec<u8>)> {
    let (width, tall) = (height * 4, height * 2);
    let (bitmap, pixels) = canvas(width, tall)?;
    let text = wide(text);
    // SAFETY: what is selected into the context is taken out before it goes.
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        let font = CreateFontW(
            -height,
            0,
            0,
            0,
            FW_BOLD as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            ANTIALIASED_QUALITY as u32,
            0,
            w!("Segoe UI"),
        );
        let old_bitmap = SelectObject(dc, bitmap);
        let old_font = SelectObject(dc, font);
        SetBkMode(dc, TRANSPARENT as i32);
        // White on black: any channel is the cover.
        SetTextColor(dc, 0x00ff_ffff);
        let mut room = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: tall,
        };
        let flags = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP;
        DrawTextW(dc, text.as_ptr(), -1, &mut room, flags);
        GdiFlush();
        SelectObject(dc, old_font);
        SelectObject(dc, old_bitmap);
        DeleteObject(font);
        DeleteDC(dc);
    }
    let cover: Vec<u8> = pixels.chunks(4).map(|pixel| pixel[1]).collect();
    // SAFETY: the pixels are copied out and not touched after this.
    unsafe { DeleteObject(bitmap) };
    let width = width as usize;
    let inked = |at: &usize| cover[*at] > 0;
    let columns = (0..cover.len()).filter(inked).map(|at| at % width);
    let (left, right) = (columns.clone().min()?, columns.max()?);
    let mut rows = (0..cover.len()).filter(inked).map(|at| at / width);
    let top = rows.next()?;
    let bottom = rows.next_back().unwrap_or(top);
    let cut = (top..=bottom)
        .flat_map(|row| cover[row * width + left..=row * width + right].iter())
        .copied()
        .collect();
    Some((right - left + 1, bottom - top + 1, cut))
}

/// Puts `color` over a pixel, covering this much of it.
fn over(pixel: &mut [u8], color: [u8; 3], cover: f32) {
    let under = f32::from(pixel[3]) / 255. * (1. - cover);
    let all = cover + under;
    if all <= 0. {
        return;
    }
    for (to, from) in pixel.iter_mut().zip(color) {
        *to = ((f32::from(from) * cover + f32::from(*to) * under) / all).round() as u8;
    }
    pixel[3] = (all * 255.).round() as u8;
}

/// Draws the number on a red spot in the upper right corner.
fn add_number(pixels: &mut [u8], size: usize, text: &str) -> Option<()> {
    // Blue first, as Windows keeps them.
    const RED: [u8; 3] = [0x4d, 0x48, 0xe5];
    const WHITE: [u8; 3] = [0xff; 3];
    let tall = (size as f32 * 0.69).round();
    let (width, height, cover) = inked(text, (tall * 0.95).round() as i32)?;
    // Round for one digit, longer for two characters.
    let wide = tall.max(width as f32 + 3.).min(size as f32);
    let radius = tall / 2.;
    let (left, right) = (size as f32 - wide + radius, size as f32 - radius);
    for y in 0..size {
        for x in 0..size {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let dx = px - px.clamp(left, right.max(left));
            let spot = (radius + 0.5 - dx.hypot(py - radius)).clamp(0., 1.);
            if spot > 0. {
                over(&mut pixels[(y * size + x) * 4..][..4], RED, spot);
            }
        }
    }
    let x0 = (size as f32 - wide / 2. - width as f32 / 2.)
        .round()
        .max(0.) as usize;
    let y0 = (radius - height as f32 / 2.).round().max(0.) as usize;
    for y in 0..height.min(size - y0) {
        for x in 0..width.min(size - x0) {
            let cover = f32::from(cover[y * width + x]) / 255.;
            over(
                &mut pixels[((y0 + y) * size + x0 + x) * 4..][..4],
                WHITE,
                cover,
            );
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    // Not all of the module: it brings the kit's own `#[test]` with it.
    use super::{Entry, Only, Pick, add_number, claim_name, native_menu, number, wide};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DestroyMenu, GetMenuItemCount, GetMenuItemID, GetMenuState, GetMenuStringW, MF_BYPOSITION,
        MF_CHECKED, MF_GRAYED, MF_SEPARATOR,
    };

    fn item(title: &str, checked: bool, pick: Option<Pick>) -> Entry {
        Entry::Item {
            title: title.into(),
            checked,
            pick,
        }
    }

    #[test]
    fn the_claim_is_one_for_each_folder_of_data() {
        let of = |dir: &str| claim_name(&wide(&format!("boxfish {dir} {}", std::process::id())));
        let held = Only::take(&of("a")).expect("free");
        assert!(Only::take(&of("a")).is_none());
        assert!(Only::take(&of("b")).is_some());
        drop(held);
        assert!(Only::take(&of("a")).is_some());
    }

    #[test]
    fn the_menu_of_windows_says_what_the_entries_say() {
        let entries = [
            item("Туннели", false, None),
            item("R&D", true, Some(Pick::Tunnel("a".into()))),
            Entry::Line,
            item("Завершить Boxfish", false, Some(Pick::Quit)),
        ];
        let menu = native_menu(&entries);
        let read = |at: u32| {
            let mut text = [0u16; 64];
            // SAFETY: the menu is live and the buffer is as long as said.
            unsafe {
                let length = GetMenuStringW(menu, at, text.as_mut_ptr(), 64, MF_BYPOSITION);
                let state = GetMenuState(menu, at, MF_BYPOSITION);
                let id = GetMenuItemID(menu, at as i32);
                (
                    String::from_utf16_lossy(&text[..length as usize]),
                    state,
                    id,
                )
            }
        };
        // SAFETY: the menu is live.
        assert_eq!(unsafe { GetMenuItemCount(menu) }, 4);
        assert!(read(0).1 & MF_GRAYED != 0);
        let tunnel = read(1);
        assert_eq!((tunnel.0.as_str(), tunnel.2), ("R&&D", 2));
        assert!(tunnel.1 & MF_CHECKED != 0 && tunnel.1 & MF_GRAYED == 0);
        assert!(read(2).1 & MF_SEPARATOR != 0);
        assert_eq!(read(3).2, 4);
        // SAFETY: not used after.
        unsafe { DestroyMenu(menu) };
    }

    #[test]
    fn the_number_stands_in_the_corner_at_every_scale() {
        for size in [16, 20, 24, 32] {
            for text in ["1", "8", "9+"] {
                let mut pixels = vec![0u8; size * size * 4];
                add_number(&mut pixels, size, text).unwrap();
                let at = |x: usize, y: usize| &pixels[(y * size + x) * 4..][..4];
                // The spot touches the right side; the far corner stays clear.
                assert!(at(size - 1, size / 3)[3] > 0, "{size} {text}");
                assert_eq!(at(0, size - 1)[3], 0, "{size} {text}");
                // Red around, white in the figure.
                let all = || pixels.chunks(4);
                assert!(
                    all().any(|p| p == [0x4d, 0x48, 0xe5, 0xff]),
                    "{size} {text}"
                );
                assert!(all().any(|p| p[0] > 200 && p[1] > 200), "{size} {text}");
            }
        }
        assert_eq!(
            (number(3), number(9), number(12)),
            ("3".into(), "9".into(), "9+".into())
        );
    }
}
