//! The icon by the clock: it shows while the player runs, with a window open or not, and it is the
//! one place to open or quit a player that an AI client started.
//!
//! A click opens a window, and a right click shows a menu: Open, Play or Pause, Next, Previous and
//! Quit. The tooltip names what is heard. A failure of the player that nobody may be looking at
//! (the engine, a sign-in Apple refuses, a plugin that stopped) is said by a balloon from the icon
//! ([`Icon::balloon`]: `Shell_NotifyIconW` with `NIF_INFO`), once per cause while the player runs and
//! only while no window is attached (see [`crate::media_keys::Balloons`]); a click on it opens a
//! window, which shows the failure on its status line. The image follows the taskbar's theme: the mark for a
//! dark taskbar or for a light one, read once at start and again only when Windows says the
//! colours changed. Nothing here polls or runs a timer.
//!
//! The icon lives on the player's one message window thread (see [`crate::media_keys`]): that
//! thread owns the window the icon's messages go to. What the icon does reaches the loop through
//! the inbox, as [`Update::Tray`](crate::inbox::Update::Tray); whether the icon shows reaches it
//! as [`Update::TrayShown`](crate::inbox::Update::TrayShown), so that a player with no icon can
//! still idle out.
//!
//! The pure part of this module (the menu's ids, the tooltip, the theme, which clicks count) runs
//! anywhere. The part that talks to Explorer is Windows only, and goes through [`Shell`], which
//! the tests replace so that none of them puts an icon in the real notification area.

use prestissimo_protocol::control::NowPlaying;
use std::time::{Duration, Instant};

/// What the icon's menu asks for. It reaches the loop as `Update::Tray`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayAction {
    /// Open a window, as the Start menu entry does.
    Open,
    /// Play when paused, pause when playing: the media key's one button.
    PlayPause,
    Next,
    Previous,
    /// Quit the player: the music stops and the icon goes.
    Quit,
}

/// The menu's item ids.
pub const ID_OPEN: u16 = 1;
pub const ID_PLAY_PAUSE: u16 = 2;
pub const ID_NEXT: u16 = 3;
pub const ID_PREVIOUS: u16 = 4;
pub const ID_QUIT: u16 = 5;

/// What a menu item asks for; None for an id the menu does not have (0 is what a menu that was
/// dismissed gives back).
pub fn tray_action(menu_id: u16) -> Option<TrayAction> {
    Some(match menu_id {
        ID_OPEN => TrayAction::Open,
        ID_PLAY_PAUSE => TrayAction::PlayPause,
        ID_NEXT => TrayAction::Next,
        ID_PREVIOUS => TrayAction::Previous,
        ID_QUIT => TrayAction::Quit,
        _ => return None,
    })
}

/// The longest tooltip, in UTF-16 units: Windows keeps 128 including the end mark.
pub const TOOLTIP_UNITS: usize = 127;

/// The longest balloon text, in UTF-16 units: Windows keeps 256 including the end mark. It is
/// written once, with the sentences that must fit it ([`prestissimo_protocol::failure`]).
pub use prestissimo_protocol::failure::BALLOON_UNITS;
/// The longest balloon title: 64 including the end mark.
pub const BALLOON_TITLE_UNITS: usize = 63;
/// What a balloon from the icon is titled.
pub const BALLOON_TITLE: &str = NAME;

/// `text` as a balloon holds it: cut to [`BALLOON_UNITS`], never through a surrogate pair. Every
/// sentence of [`prestissimo_protocol::failure`] fits whole.
pub fn balloon_text(text: &str) -> &str {
    cut(text, BALLOON_UNITS)
}

/// The tooltip when nothing is heard.
const NAME: &str = "Prestissimo";

/// "Prestissimo", or "Prestissimo: {name}, {artist}" while a song is in the player, cut to
/// [`TOOLTIP_UNITS`].
pub fn tooltip(now: Option<&NowPlaying>) -> String {
    match now {
        Some(now) => tooltip_of(&now.song.name, &now.song.artist),
        None => NAME.to_owned(),
    }
}

/// [`tooltip`] for a song's name and artist. A song with no artist is only its name, and one with
/// no name is only the player's.
pub(crate) fn tooltip_of(name: &str, artist: &str) -> String {
    let text = match (name.is_empty(), artist.is_empty()) {
        (true, _) => return NAME.to_owned(),
        (false, true) => format!("{NAME}: {name}"),
        (false, false) => format!("{NAME}: {name}, {artist}"),
    };
    cut(&text, TOOLTIP_UNITS).to_owned()
}

/// The longest start of `text` that is at most `units` UTF-16 units: never through a surrogate
/// pair, so never a half character.
fn cut(text: &str, units: usize) -> &str {
    let mut used = 0;
    for (at, c) in text.char_indices() {
        used += c.len_utf16();
        if used > units {
            return &text[..at];
        }
    }
    text
}

/// Whether the taskbar is light, from `SystemUsesLightTheme`: 1 is light, and anything else,
/// including a value that is not there (Windows before it had one), is dark.
pub(crate) fn is_light(value: Option<u32>) -> bool {
    value == Some(1)
}

/// The resource id of the mark for a dark taskbar: the first image of `prestissimo.rc`, which the
/// Start menu shortcut (`prestissimo.exe,0`) shows too. The one place the ids are spelled out
/// here; the resource file's own lines are the other.
pub const ICON_DARK_BG: u16 = 1;
/// The resource id of the mark for a light taskbar: the second image of `prestissimo.rc`.
pub const ICON_LIGHT_BG: u16 = 2;

/// The resource id of the image for a taskbar.
pub(crate) fn image_id(light: bool) -> u16 {
    if light {
        ICON_LIGHT_BG
    } else {
        ICON_DARK_BG
    }
}

/// Whether the taskbar is light: `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`,
/// `SystemUsesLightTheme`. It is read once as the icon is made and again on Windows' own word that
/// the colours changed, never on a timer.
#[cfg(windows)]
pub fn light_taskbar() -> bool {
    use windows::core::w;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: the buffer is a u32 and `size` says so; the call only writes into them.
    let found = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    is_light((found == ERROR_SUCCESS).then_some(value))
}

#[cfg(not(windows))]
pub fn light_taskbar() -> bool {
    false
}

/// What a click on the icon asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Click {
    Open,
    Menu,
}

/// The mouse and keyboard messages the shell sends for the icon (the low word of the callback's
/// `lParam`). Windows sends the old mouse messages, or the version 4 ones (`NIN_SELECT` and
/// `WM_CONTEXTMENU`, which also come for the keyboard) in their place, by what it was told; both
/// are taken, and [`Clicks`] makes one click one action.
const WM_CONTEXTMENU: u32 = 0x007B;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;
const NIN_SELECT: u32 = 0x0400;
const NIN_KEYSELECT: u32 = 0x0401;
/// A click on a balloon: it opens a window, where the failure it said is on the status line.
const NIN_BALLOONUSERCLICK: u32 = 0x0405;

/// What a message from the icon asks for: a left click or Enter opens, a right click or the menu
/// key shows the menu, a click on a balloon opens too, and everything else (the pointer moving over
/// it, a balloon coming or going) is nothing.
pub(crate) fn click(event: u32) -> Option<Click> {
    match event {
        WM_LBUTTONUP | NIN_SELECT | NIN_KEYSELECT | NIN_BALLOONUSERCLICK => Some(Click::Open),
        WM_RBUTTONUP | WM_CONTEXTMENU => Some(Click::Menu),
        _ => None,
    }
}

/// A click that comes as two messages (the old one and the version 4 one) is one action: the pair
/// arrives within a few milliseconds, and a menu is never asked for twice this quickly.
const ONE_CLICK: Duration = Duration::from_millis(300);

/// Which clicks count. Pure: the clock, and Windows' double-click time (see [`double_click_time`]),
/// are parameters.
#[derive(Debug)]
pub(crate) struct Clicks {
    open: Option<Instant>,
    menu: Option<Instant>,
    /// How soon after a click to open a second is part of the same one: the double-click time, which
    /// the user sets (500 ms until they do), and never under [`ONE_CLICK`]. Opening twice would leave
    /// two windows, and the first would close saying Prestissimo opened in another.
    open_window: Duration,
}

impl Clicks {
    /// Clicks for a user whose double click takes `double_click` at most.
    pub(crate) fn new(double_click: Duration) -> Clicks {
        Clicks { open: None, menu: None, open_window: double_click.max(ONE_CLICK) }
    }

    /// Whether this click, at `at`, is a new one.
    pub(crate) fn accept(&mut self, click: Click, at: Instant) -> bool {
        let (last, window) = match click {
            Click::Open => (&mut self.open, self.open_window),
            Click::Menu => (&mut self.menu, ONE_CLICK),
        };
        if last.is_some_and(|before| at.saturating_duration_since(before) < window) {
            return false;
        }
        *last = Some(at);
        true
    }

    /// The menu closed at `at`: a message that was queued behind the one that opened it is not a
    /// new click.
    pub(crate) fn menu_closed(&mut self, at: Instant) {
        self.menu = Some(at);
    }
}

#[cfg(windows)]
pub(crate) use shell::{double_click_time, explorer, Icon, Shell};

/// The Windows part: the icon in Explorer's notification area and its menu.
#[cfg(windows)]
mod shell {
    use super::{
        balloon_text, cut, image_id, light_taskbar, tooltip, TrayAction, BALLOON_TITLE_UNITS, BALLOON_UNITS, ID_NEXT, ID_OPEN, ID_PLAY_PAUSE, ID_PREVIOUS, ID_QUIT,
        TOOLTIP_UNITS,
    };
    use std::sync::Arc;
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{HINSTANCE, HWND, POINT};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
    use windows::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_ERROR, NIM_ADD, NIM_DELETE, NIM_MODIFY,
        NIM_SETVERSION, NOTIFYICONDATAW, NOTIFYICON_VERSION_4, NOTIFY_ICON_DATA_FLAGS, NOTIFY_ICON_MESSAGE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, LoadIconW, LoadImageW, PostMessageW, SetForegroundWindow,
        SetMenuDefaultItem, TrackPopupMenu, HICON, HMENU, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, MF_SEPARATOR, MF_STRING, SM_CXSMICON,
        TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_NULL,
    };

    /// Explorer's side of the icon: `Shell_NotifyIconW`, the taskbar's theme and the menu. The
    /// tests replace it, so that none of them puts an icon in the real notification area or a
    /// menu on the screen.
    pub(crate) trait Shell: Send + Sync + std::fmt::Debug {
        /// `Shell_NotifyIconW`: whether the shell took it.
        fn notify(&self, message: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) -> bool;

        /// Whether the taskbar is light (see [`light_taskbar`]).
        fn light_taskbar(&self) -> bool {
            light_taskbar()
        }

        /// Shows the icon's menu at `at` and waits for a choice (see [`pick`]); None when it was
        /// dismissed. The tests choose without a menu: none of them puts one on the screen.
        fn choose(&self, hwnd: HWND, playing: bool, at: POINT) -> Option<TrayAction> {
            pick(hwnd, playing, at)
        }
    }

    /// The real one.
    #[derive(Debug)]
    struct Explorer;

    impl Shell for Explorer {
        fn notify(&self, message: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) -> bool {
            // SAFETY: `data` is a whole, initialised NOTIFYICONDATAW that lives for the call.
            unsafe { Shell_NotifyIconW(message, data) }.as_bool()
        }
    }

    /// The real shell, for a player (the tests give their own).
    pub(crate) fn explorer() -> Arc<dyn Shell> {
        Arc::new(Explorer)
    }

    /// How long the user's double click takes at most: Windows' setting (500 ms until it is changed).
    /// Read once, as the player starts: a click that comes sooner after another than this is the
    /// second of a double click.
    pub(crate) fn double_click_time() -> std::time::Duration {
        // SAFETY: a plain call with no arguments.
        std::time::Duration::from_millis(u64::from(unsafe { GetDoubleClickTime() }))
    }

    /// The icon's one id: there is one icon per message window.
    const ICON_ID: u32 = 1;

    /// An icon image, destroyed when it is let go if it was loaded for the icon alone.
    struct Image {
        icon: HICON,
        owned: bool,
    }

    impl Image {
        /// The image of the taskbar's theme at `size` pixels. The program carries the two marks
        /// as resources (`prestissimo.rc`); a program without them (a test's) shows the
        /// system's plain application icon, so that there is always an icon to quit from.
        fn load(light: bool, size: i32) -> Option<Image> {
            // SAFETY: plain loads; a resource id is passed as a pointer, as MAKEINTRESOURCE does.
            unsafe {
                let module = GetModuleHandleW(None).ok().map(HINSTANCE::from);
                let id = PCWSTR(image_id(light) as usize as *const u16);
                if let Ok(handle) = LoadImageW(module, id, IMAGE_ICON, size, size, LR_DEFAULTCOLOR) {
                    return Some(Image { icon: HICON(handle.0), owned: true });
                }
                LoadIconW(None, IDI_APPLICATION).ok().map(|icon| Image { icon, owned: false })
            }
        }
    }

    impl Drop for Image {
        fn drop(&mut self) {
            if self.owned {
                // SAFETY: the icon was loaded here, and the shell keeps its own copy.
                unsafe {
                    let _ = DestroyIcon(self.icon);
                }
            }
        }
    }

    /// The icon, on the message window's thread. It is made with the window, and shows only once
    /// [`Icon::add`] says so: keys nobody asked for an icon (a test's) never put one in the
    /// notification area.
    pub(crate) struct Icon {
        hwnd: HWND,
        shell: Arc<dyn Shell>,
        /// The message the shell sends the window for what happens to the icon.
        callback: u32,
        light: bool,
        /// What the shell has been given last.
        image: Option<Image>,
        tip: String,
        added: bool,
        /// The shell was told to send version 4 messages, which carry the icon's place.
        version4: bool,
    }

    impl Icon {
        /// An icon for `hwnd`, not shown yet. The taskbar's theme is read now.
        pub(crate) fn new(hwnd: HWND, shell: Arc<dyn Shell>, callback: u32) -> Icon {
            let light = shell.light_taskbar();
            Icon { hwnd, shell, callback, light, image: None, tip: tooltip(None), added: false, version4: false }
        }

        fn data(&self, flags: NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
            NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: ICON_ID,
                uFlags: flags,
                uCallbackMessage: self.callback,
                hIcon: self.image.as_ref().map_or(HICON::default(), |image| image.icon),
                szTip: tip_units(&self.tip),
                ..Default::default()
            }
        }

        /// The image for the taskbar's theme, at the small icon size of the window's display
        /// scaling: 16 pixels at 100% up to 64 at 400%, each from the size the file has.
        fn load(&self) -> Option<Image> {
            // SAFETY: plain calls on our own window.
            let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForWindow(self.hwnd).max(96)) };
            Image::load(self.light, size.max(16))
        }

        /// Shows the icon, with the tooltip it has and version 4 messages. Idempotent. It tries a
        /// change when the add is refused: the shell may have taken an add that timed out.
        pub(crate) fn add(&mut self) -> bool {
            if self.added {
                return true;
            }
            self.image = self.load();
            let data = self.data(NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP);
            if !(self.shell.notify(NIM_ADD, &data) || self.shell.notify(NIM_MODIFY, &data)) {
                return false;
            }
            let mut version = self.data(NOTIFY_ICON_DATA_FLAGS(0));
            version.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            self.version4 = self.shell.notify(NIM_SETVERSION, &version);
            self.added = true;
            true
        }

        /// The taskbar was made again (Explorer restarted) and knows no icon: shows it again.
        pub(crate) fn add_again(&mut self) -> bool {
            self.added = false;
            self.add()
        }

        /// Changes the tooltip, if it is a different one.
        pub(crate) fn set_tip(&mut self, tip: &str) {
            if self.tip == tip {
                return;
            }
            self.tip = tip.to_owned();
            if self.added {
                let data = self.data(NIF_TIP | NIF_SHOWTIP);
                self.shell.notify(NIM_MODIFY, &data);
            }
        }

        /// Says `text` by a balloon (a toast, on Windows 10 and later) from the icon, under `title`,
        /// marked as an error: `Shell_NotifyIconW` with `NIF_INFO`. False when the icon does not
        /// show or the shell refused. Whether the user sees it is the shell's (a quiet hour, a
        /// hidden icon): the failure is on the status line and in the log besides.
        pub(crate) fn balloon(&mut self, title: &str, text: &str) -> bool {
            if !self.added {
                return false;
            }
            let mut data = self.data(NIF_INFO);
            data.szInfo = fixed_units::<{ BALLOON_UNITS + 1 }>(balloon_text(text));
            data.szInfoTitle = fixed_units::<{ BALLOON_TITLE_UNITS + 1 }>(cut(title, BALLOON_TITLE_UNITS));
            data.dwInfoFlags = NIIF_ERROR;
            self.shell.notify(NIM_MODIFY, &data)
        }

        /// Windows said the colours changed: the other mark, if the taskbar's theme did.
        pub(crate) fn theme_changed(&mut self) {
            let light = self.shell.light_taskbar();
            if light != self.light {
                self.light = light;
                self.reload();
            }
        }

        /// The image again at the display's scaling, as it changed (or with the theme).
        pub(crate) fn reload(&mut self) {
            if !self.added {
                return;
            }
            let Some(image) = self.load() else { return };
            let mut data = self.data(NIF_ICON);
            data.hIcon = image.icon;
            if self.shell.notify(NIM_MODIFY, &data) {
                self.image = Some(image);
            }
        }

        /// Where a message from the icon says it is, in screen pixels: the shell gives it with
        /// version 4, and otherwise the pointer is where it was clicked.
        pub(crate) fn anchor(&self, wparam: usize) -> POINT {
            if self.version4 {
                // The low and high words of wParam are signed screen coordinates.
                return POINT { x: (wparam & 0xFFFF) as u16 as i16 as i32, y: ((wparam >> 16) & 0xFFFF) as u16 as i16 as i32 };
            }
            let mut at = POINT::default();
            // SAFETY: `at` is valid for the call.
            let _ = unsafe { GetCursorPos(&mut at) };
            at
        }

        /// Takes the icon away. As a player goes it must be done: the shell does not notice that
        /// a process ended until the pointer passes over its icon.
        pub(crate) fn delete(&mut self) {
            if self.added {
                let data = self.data(NOTIFY_ICON_DATA_FLAGS(0));
                self.shell.notify(NIM_DELETE, &data);
                self.added = false;
            }
        }
    }

    impl Drop for Icon {
        fn drop(&mut self) {
            self.delete();
        }
    }

    /// `text` as the shell's tooltip field: at most [`TOOLTIP_UNITS`] units and an end mark.
    fn tip_units(text: &str) -> [u16; 128] {
        let mut units = [0u16; 128];
        for (slot, unit) in units.iter_mut().zip(text.encode_utf16().take(TOOLTIP_UNITS)) {
            *slot = unit;
        }
        units
    }

    /// `text` in a field of `N` units, which it fills as far as it goes and ends with a mark (text
    /// that is longer than `N - 1` units is cut by the caller, whole characters only).
    fn fixed_units<const N: usize>(text: &str) -> [u16; N] {
        let mut units = [0u16; N];
        for (slot, unit) in units.iter_mut().zip(text.encode_utf16().take(N - 1)) {
            *slot = unit;
        }
        units
    }

    /// A popup menu, destroyed when it is let go.
    struct Menu(HMENU);

    impl Drop for Menu {
        fn drop(&mut self) {
            // SAFETY: the menu was made here and is not in use any more.
            unsafe {
                let _ = DestroyMenu(self.0);
            }
        }
    }

    /// Shows the icon's menu at `at` and waits for a choice, which it gives back (None when the
    /// menu was dismissed). It runs the menu's own message loop, so the caller holds nothing
    /// that a message could need while it runs. Play or Pause says what pressing it does.
    fn pick(hwnd: HWND, playing: bool, at: POINT) -> Option<TrayAction> {
        // SAFETY: plain calls on a menu made here and on our own window.
        unsafe {
            let menu = Menu(CreatePopupMenu().ok()?);
            let items: [(usize, PCWSTR); 4] = [
                (ID_OPEN as usize, w!("Open")),
                (ID_PLAY_PAUSE as usize, if playing { w!("Pause") } else { w!("Play") }),
                (ID_NEXT as usize, w!("Next")),
                (ID_PREVIOUS as usize, w!("Previous")),
            ];
            AppendMenuW(menu.0, MF_STRING, items[0].0, items[0].1).ok()?;
            AppendMenuW(menu.0, MF_SEPARATOR, 0, PCWSTR::null()).ok()?;
            for (id, label) in &items[1..] {
                AppendMenuW(menu.0, MF_STRING, *id, *label).ok()?;
            }
            AppendMenuW(menu.0, MF_SEPARATOR, 0, PCWSTR::null()).ok()?;
            AppendMenuW(menu.0, MF_STRING, ID_QUIT as usize, w!("Quit")).ok()?;
            let _ = SetMenuDefaultItem(menu.0, ID_OPEN as u32, 0);
            // The menu closes when the user clicks elsewhere only if its window is the
            // foreground one; a message after it lets the menu end cleanly.
            let _ = SetForegroundWindow(hwnd);
            let chosen = TrackPopupMenu(menu.0, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, at.x, at.y, None, hwnd, None);
            let _ = PostMessageW(Some(hwnd), WM_NULL, Default::default(), Default::default());
            u16::try_from(chosen.0).ok().and_then(super::tray_action)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use crate::catalog::FakeCatalog;
    use crate::engine::RecordingEngine;
    use crate::inbox::{inbox, Update};
    use prestissimo_apple::Song;
    use prestissimo_protocol::control::{ControlRequest, ControlResponse, SongInfo};
    use prestissimo_protocol::{Command, Event};

    fn np(name: &str, artist: &str) -> NowPlaying {
        NowPlaying {
            song: SongInfo { catalog_id: Some("c1".into()), name: name.into(), artist: artist.into(), album: "Album".into(), duration_ms: 200_000, rating: None },
            state: "playing".into(),
            position: 1.0,
            duration: 200.0,
            volume_percent: 50,
        }
    }

    #[test]
    fn menu_ids_map_to_actions() {
        assert_eq!(tray_action(1), Some(TrayAction::Open));
        assert_eq!(tray_action(2), Some(TrayAction::PlayPause));
        assert_eq!(tray_action(3), Some(TrayAction::Next));
        assert_eq!(tray_action(4), Some(TrayAction::Previous));
        assert_eq!(tray_action(5), Some(TrayAction::Quit));
        assert_eq!(tray_action(0), None, "a dismissed menu");
        assert_eq!(tray_action(6), None);
        assert_eq!(tray_action(u16::MAX), None);
    }

    #[test]
    fn the_tooltip_names_what_is_heard_and_fits_windows_limit() {
        assert_eq!(tooltip(None), "Prestissimo");
        assert_eq!(tooltip(Some(&np("Song 001", "Artist"))), "Prestissimo: Song 001, Artist");
        assert_eq!(tooltip(Some(&np("Song 001", ""))), "Prestissimo: Song 001", "no dangling comma");
        assert_eq!(tooltip(Some(&np("", "Artist"))), "Prestissimo", "no name, no song to name");

        // A 300 character title: cut to the limit, and the limit is full.
        let long = tooltip(Some(&np(&"x".repeat(300), "Artist")));
        assert_eq!(long.encode_utf16().count(), TOOLTIP_UNITS);
        assert!(long.starts_with("Prestissimo: xxx"));

        // Characters outside the basic plane are two units: the cut never splits one.
        let title = format!("a{}", "\u{1F600}".repeat(100));
        let cut = tooltip(Some(&np(&title, "Artist")));
        let units = cut.encode_utf16().count();
        assert!(units <= TOOLTIP_UNITS, "{units} units");
        assert_eq!(units, 126, "13 for the name, 1 for the a, and 56 whole pairs");
        assert!(cut.ends_with('\u{1F600}'), "ends on a whole character: {cut:?}");

        // Text that fits is not touched, and the limit itself fits.
        let exact = "y".repeat(TOOLTIP_UNITS - "Prestissimo: ".len());
        assert_eq!(tooltip(Some(&np(&exact, ""))).encode_utf16().count(), TOOLTIP_UNITS);
        assert!(tooltip(Some(&np(&exact, ""))).ends_with('y'));
    }

    /// A balloon holds 255 units of text and 63 of a title, and is cut to that in whole characters:
    /// every sentence the failures share fits whole, and a longer text (a plugin's own words) is cut.
    #[test]
    fn a_balloons_text_fits_windows_limit_and_every_shared_sentence_fits_whole() {
        use prestissimo_protocol::failure;
        for sentence in [failure::MISSING_DLL, failure::WRONG_DLL, failure::DAMAGED_FILE, failure::CRASHED, failure::NOT_STARTED, failure::ACCESS_DENIED, failure::POLICY_BLOCKED, failure::DID_NOT_START] {
            assert_eq!(balloon_text(sentence), sentence);
        }
        assert_eq!(balloon_text(&failure::exit_sentence(0xFFFF_FFFF)), failure::exit_sentence(0xFFFF_FFFF));
        assert_eq!(balloon_text("short"), "short");
        assert_eq!(balloon_text(&"x".repeat(400)).encode_utf16().count(), BALLOON_UNITS);
        let long = format!("a{}", "\u{1F600}".repeat(200));
        let cut = balloon_text(&long);
        assert!(cut.encode_utf16().count() <= BALLOON_UNITS, "{} units", cut.encode_utf16().count());
        assert!(cut.ends_with('\u{1F600}'), "ends on a whole character");
        assert_eq!(BALLOON_TITLE, "Prestissimo");
        assert!(BALLOON_TITLE.encode_utf16().count() <= BALLOON_TITLE_UNITS);
    }

    #[test]
    fn the_taskbar_theme_picks_the_mark() {
        assert!(is_light(Some(1)));
        assert!(!is_light(Some(0)), "a dark taskbar");
        assert!(!is_light(None), "a Windows with no such setting is dark");
        assert!(!is_light(Some(2)));
        assert_eq!((ICON_DARK_BG, ICON_LIGHT_BG), (1, 2), "the ids prestissimo.rc gives the two images");
        assert_eq!(image_id(false), ICON_DARK_BG, "the dark-background mark is the first image");
        assert_eq!(image_id(true), ICON_LIGHT_BG);
    }

    #[test]
    fn clicks_open_or_show_the_menu_and_one_click_is_one_action() {
        assert_eq!(click(WM_LBUTTONUP), Some(Click::Open));
        assert_eq!(click(NIN_SELECT), Some(Click::Open));
        assert_eq!(click(NIN_KEYSELECT), Some(Click::Open));
        assert_eq!(click(NIN_BALLOONUSERCLICK), Some(Click::Open), "a click on a balloon opens a window, which shows what it said");
        assert_eq!(click(WM_RBUTTONUP), Some(Click::Menu));
        assert_eq!(click(WM_CONTEXTMENU), Some(Click::Menu));
        for other in [0x0200 /* WM_MOUSEMOVE */, 0x0201 /* WM_LBUTTONDOWN */, 0x0402 /* NIN_BALLOONSHOW */, 0x0404 /* NIN_BALLOONTIMEOUT */, 0] {
            assert_eq!(click(other), None, "{other:#x}");
        }
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        // A user whose double click is quick: the one click is the pair of messages, and a double
        // click that is quicker than the time.
        let mut clicks = Clicks::new(Duration::from_millis(200));
        assert!(clicks.accept(Click::Open, at(0)));
        assert!(!clicks.accept(Click::Open, at(5)), "the same click sent twice");
        assert!(!clicks.accept(Click::Open, at(250)), "the second click of a double click");
        assert!(clicks.accept(Click::Open, at(400)), "a later click is a new one");
        assert!(clicks.accept(Click::Menu, at(401)), "the menu is counted apart");
        assert!(!clicks.accept(Click::Menu, at(402)));
        clicks.menu_closed(at(5_000));
        assert!(!clicks.accept(Click::Menu, at(5_100)), "a message queued behind the one that opened the menu");
        assert!(clicks.accept(Click::Menu, at(5_400)));
    }

    /// Windows' double click takes 500 ms until the user changes it, and many people double-click
    /// the icon: a second click at 400 ms is part of it, and opens no second window. A slower
    /// double click (the setting goes up to 900 ms) is longer still. The window is never short of
    /// the pair of messages one click sends.
    #[test]
    fn a_double_click_opens_one_window_whatever_the_users_double_click_time() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        for (double_click, second, opens) in [(500, 400, false), (500, 499, false), (500, 500, true), (900, 800, false), (900, 900, true), (200, 250, false), (0, 250, false), (0, 300, true)] {
            let mut clicks = Clicks::new(Duration::from_millis(double_click));
            assert!(clicks.accept(Click::Open, at(0)));
            assert_eq!(clicks.accept(Click::Open, at(second)), opens, "a double click time of {double_click} ms, the second click at {second} ms");
        }
        // The menu is not a double click: a right click is one pair of messages whatever the setting.
        let mut clicks = Clicks::new(Duration::from_millis(900));
        assert!(clicks.accept(Click::Menu, at(0)));
        assert!(clicks.accept(Click::Menu, at(300)));
    }

    type TestApp = App<FakeCatalog, RecordingEngine>;

    fn songs() -> Vec<SongInfo> {
        (0..3).map(|i| SongInfo { catalog_id: Some(format!("c{i}")), name: format!("Song {i:03}"), duration_ms: 200_000, ..Default::default() }).collect()
    }

    /// An app with an inbox that plays c0, as the player has it.
    fn playing() -> (TestApp, crate::inbox::Notifier) {
        let catalog = FakeCatalog::new((0..3).map(|i| Song { catalog_id: Some(format!("c{i}")), name: format!("Song {i:03}"), duration_ms: 200_000, ..Default::default() }).collect());
        let mut app = App::new(catalog, RecordingEngine::default(), crate::state::Saved::default());
        let (n, inbox) = inbox();
        app.set_inbox(inbox);
        assert_eq!(app.handle_control(ControlRequest::Play { songs: songs(), start: 0 }), ControlResponse::Ok);
        app.on_engine_event(Event::Playing { catalog_id: "c0".into(), position: 0.0, duration: 200.0, first_audio_ms: None });
        app.engine_mut().take_sent();
        (app, n)
    }

    fn current(app: &TestApp) -> &str {
        app.queue().current().and_then(|song| song.catalog_id.as_deref()).unwrap_or("")
    }

    #[test]
    fn tray_actions_reach_the_transport() {
        let (mut app, n) = playing();
        assert_eq!(current(&app), "c0");

        n.send(Update::Tray(TrayAction::PlayPause));
        app.poll_inbox();
        assert_eq!(app.engine_mut().take_sent(), vec![Command::Pause], "playing: the one button pauses, as Space does");
        app.on_engine_event(Event::Paused { catalog_id: "c0".into(), position: 3.0 });
        n.send(Update::Tray(TrayAction::PlayPause));
        app.poll_inbox();
        assert_eq!(app.engine_mut().take_sent(), vec![Command::Resume], "paused: it plays on");
        app.on_engine_event(Event::Playing { catalog_id: "c0".into(), position: 3.0, duration: 200.0, first_audio_ms: None });

        n.send(Update::Tray(TrayAction::Next));
        app.poll_inbox();
        assert_eq!(current(&app), "c1", "the next song");
        assert!(
            app.engine_mut().take_sent().iter().any(|c| matches!(c, Command::Play { catalog_id, .. } if catalog_id == "c1")),
            "and the engine is told to play it"
        );

        n.send(Update::Tray(TrayAction::Previous));
        app.poll_inbox();
        assert_eq!(current(&app), "c0", "the song before");

        assert!(!app.should_quit());
        n.send(Update::Tray(TrayAction::Quit));
        app.poll_inbox();
        assert!(app.should_quit(), "Quit quits the player");
        assert!(app.engine_mut().take_sent().contains(&Command::Shutdown), "and the engine goes with it");
    }

    #[test]
    fn the_icon_shown_reaches_the_app_from_the_inbox() {
        let (mut app, n) = playing();
        assert!(!app.icon_shown(), "no icon until the message window says so");
        n.send(Update::TrayShown(true));
        app.poll_inbox();
        assert!(app.icon_shown());
        n.send(Update::TrayShown(false));
        app.poll_inbox();
        assert!(!app.icon_shown(), "an icon that could not come back lets the idle exit apply again");
    }

    #[test]
    fn open_runs_the_start_menu_command() {
        use crate::launch::open_command;
        use std::path::Path;
        let exe = Path::new(r"C:\Programs\prestissimo.exe");
        let wt = Path::new(r"C:\Apps\wt.exe");
        let (program, args) = open_command(Some(wt), exe);
        assert_eq!(program, wt);
        assert_eq!(args, ["-w", "new", "--title", "Prestissimo", r"C:\Programs\prestissimo.exe"]);
        let (program, args) = open_command(None, exe);
        assert_eq!(program, exe, "no Windows Terminal: the program in a console of its own");
        assert!(args.is_empty());
    }

    #[test]
    fn open_hands_the_window_to_the_opener_the_player_gave_and_does_nothing_without_one() {
        use std::cell::Cell;
        use std::rc::Rc;
        let (mut app, n) = playing();
        // No opener (a test's app, which has no icon): Open starts
        // nothing, so that no test opens a window.
        n.send(Update::Tray(TrayAction::Open));
        app.poll_inbox();
        assert_eq!(app.status(), None);
        let opened = Rc::new(Cell::new(0));
        app.set_window_opener({
            let opened = opened.clone();
            move || opened.set(opened.get() + 1)
        });
        n.send(Update::Tray(TrayAction::Open));
        app.poll_inbox();
        assert_eq!(opened.get(), 1, "the player's opener is asked once");
        n.send(Update::Tray(TrayAction::Open));
        app.poll_inbox();
        assert_eq!(opened.get(), 2, "and again for the next click");
        assert!(!app.should_quit(), "Open leaves the player alone");
        assert_eq!(app.status(), None, "a failure is the opener's to tell, on its own time");
    }

    #[cfg(windows)]
    mod icon {
        use super::*;
        use crate::media_keys::{start_in, status_report, Shared};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};
        use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
        use windows::Win32::UI::Shell::{NIF_ICON, NIF_INFO, NIF_TIP, NIIF_ERROR, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICONDATAW, NOTIFY_ICON_MESSAGE};
        use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, RegisterWindowMessageW, SendMessageW, WM_SETTINGCHANGE};

        /// What the shell was asked: the message, the fields given, the tooltip and the version.
        #[derive(Clone, Debug, PartialEq)]
        struct Call {
            message: u32,
            flags: u32,
            tip: String,
            version: u32,
            /// The message the shell was told to send the window for what happens to the icon.
            callback: u32,
            /// A balloon's text and title, and its flags (`NIIF_ERROR`, say).
            info: String,
            info_title: String,
            info_flags: u32,
        }

        /// A shell that takes everything and counts it, in place of Explorer: the notification
        /// area is never touched.
        #[derive(Debug, Default)]
        struct Hook {
            calls: Mutex<Vec<Call>>,
            /// Refuses adds and changes, as a shell with no taskbar does.
            refuse: AtomicBool,
            /// Refuses balloons only, and takes everything else.
            refuse_balloons: AtomicBool,
            light: AtomicBool,
            /// Answers the next change of the icon with a right click sent to the window from
            /// inside the call, as the shell may while Explorer is waited on.
            click_in_next_change: AtomicBool,
            /// What each menu was shown for: whether it offered Pause, and where.
            menus: Mutex<Vec<(bool, i32, i32)>>,
            /// What a menu gives back.
            chosen: Mutex<Option<TrayAction>>,
        }

        impl Hook {
            fn count(&self, message: NOTIFY_ICON_MESSAGE) -> usize {
                self.calls.lock().unwrap().iter().filter(|c| c.message == message.0).count()
            }

            fn messages(&self) -> Vec<u32> {
                self.calls.lock().unwrap().iter().map(|c| c.message).collect()
            }

            fn last(&self, message: NOTIFY_ICON_MESSAGE) -> Option<Call> {
                self.calls.lock().unwrap().iter().rev().find(|c| c.message == message.0).cloned()
            }
        }

        impl Shell for Hook {
            fn notify(&self, message: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) -> bool {
                let text = |units: &[u16]| {
                    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
                    String::from_utf16_lossy(&units[..end])
                };
                // SAFETY: both fields of the union are a u32.
                let version = unsafe { data.Anonymous.uVersion };
                let call = Call {
                    message: message.0,
                    flags: data.uFlags.0,
                    tip: text(&data.szTip),
                    version,
                    callback: data.uCallbackMessage,
                    info: text(&data.szInfo),
                    info_title: text(&data.szInfoTitle),
                    info_flags: data.dwInfoFlags.0,
                };
                // Decided before the call is counted: a test that sees the call and then changes what
                // the shell takes changes the next call's answer, never this one's.
                let balloon = data.uFlags.0 & NIF_INFO.0 != 0;
                let takes = !(self.refuse.load(Ordering::Relaxed) || (balloon && self.refuse_balloons.load(Ordering::Relaxed)));
                self.calls.lock().unwrap().push(call);
                if message == NIM_MODIFY && self.click_in_next_change.swap(false, Ordering::Relaxed) {
                    // SAFETY: a synchronous send, from the window's own thread, to its window.
                    unsafe { SendMessageW(data.hWnd, data.uCallbackMessage, None, Some(LPARAM(WM_RBUTTONUP as isize))) };
                }
                takes
            }

            fn choose(&self, _hwnd: HWND, playing: bool, at: POINT) -> Option<TrayAction> {
                self.menus.lock().unwrap().push((playing, at.x, at.y));
                *self.chosen.lock().unwrap()
            }

            fn light_taskbar(&self) -> bool {
                self.light.load(Ordering::Relaxed)
            }
        }

        fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done() {
                assert!(Instant::now() < deadline, "gave up waiting for {what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        /// The message window with the hook as its shell; no SMTC is started (no song).
        fn window(hook: &Arc<Hook>) -> (crate::media_keys::MediaKeys, crate::inbox::Inbox, HWND) {
            let (n, inbox) = inbox();
            let shared = Shared::for_test(hook.clone());
            let keys = start_in(n.clone(), status_report(n), shared).expect("the message window starts");
            let hwnd = HWND(keys.window().expect("the window exists once start returns") as *mut core::ffi::c_void);
            (keys, inbox, hwnd)
        }

        fn updates(inbox: &crate::inbox::Inbox) -> Vec<String> {
            std::iter::from_fn(|| inbox.try_recv()).map(|u| format!("{u:?}")).collect()
        }

        fn taskbar_created() -> u32 {
            // SAFETY: registers (or finds) a window message by name.
            unsafe { RegisterWindowMessageW(windows::core::w!("TaskbarCreated")) }
        }

        #[test]
        fn the_icon_comes_back_after_explorer_restarts() {
            let hook = Arc::new(Hook::default());
            let (keys, inbox, hwnd) = window(&hook);
            assert_eq!(hook.count(NIM_ADD), 0, "no icon until the player asks for one");
            keys.add_tray();
            wait_until("the first add", || hook.count(NIM_ADD) == 1);
            wait_until("word that it shows", || {
                let got = updates(&inbox);
                got == ["TrayShown(true)"]
            });
            let first = hook.last(NIM_ADD).unwrap();
            assert_ne!(first.flags & NIF_ICON.0, 0, "with its image");
            assert_ne!(first.flags & NIF_TIP.0, 0, "and its tooltip");
            assert_eq!(first.tip, "Prestissimo");
            assert_eq!(hook.last(NIM_SETVERSION).unwrap().version, 4, "version 4 messages");

            // Explorer restarts and tells every top-level window.
            // SAFETY: posts to our own window.
            unsafe { PostMessageW(Some(hwnd), taskbar_created(), WPARAM(0), LPARAM(0)) }.expect("posted");
            wait_until("the second add", || hook.count(NIM_ADD) == 2);
            assert_eq!(hook.count(NIM_ADD), 2, "two adds");
            assert!(updates(&inbox).is_empty(), "it showed before and shows now: nothing new to tell the loop");

            drop(keys);
            assert_eq!(hook.count(NIM_DELETE), 1, "the icon is taken away as the window goes");
            assert_eq!(hook.messages().last().copied(), Some(NIM_DELETE.0), "last of all");
        }

        #[test]
        fn the_players_keys_add_the_icon_as_their_window_comes_up_and_take_it_away_as_they_go() {
            use crate::media_keys::LazyMediaKeys;
            let hook = Arc::new(Hook::default());
            let (n, inbox) = inbox();
            // As the player has them: the window starts on a thread of its own, and the icon is
            // asked for at once, while the window is still being made.
            let mut lazy = LazyMediaKeys::starting(n, |_: &str| {}, Arc::new(Shared::for_test(hook.clone())));
            lazy.add_tray();
            wait_until("the add", || hook.count(NIM_ADD) == 1);
            wait_until("word that it shows", || updates(&inbox) == ["TrayShown(true)"]);
            // The loop's passes take the keys over, with a song and with none.
            assert!(lazy.update(None).is_none());
            assert!(lazy.update(Some(&np("Song 001", "Artist"))).is_none());
            wait_until("the song's tooltip", || hook.last(NIM_MODIFY).is_some_and(|c| c.tip == "Prestissimo: Song 001, Artist"));
            drop(lazy);
            assert_eq!(hook.count(NIM_DELETE), 1, "the icon goes with the keys");
            assert_eq!(hook.count(NIM_ADD), 1);
        }

        #[test]
        fn an_icon_the_shell_refused_comes_when_the_taskbar_does() {
            let hook = Arc::new(Hook::default());
            hook.refuse.store(true, Ordering::Relaxed);
            let (keys, inbox, hwnd) = window(&hook);
            keys.add_tray();
            wait_until("the first try", || hook.count(NIM_ADD) == 1);
            // The refused add is followed by a change, in case the shell took one that timed out.
            wait_until("its change", || hook.count(NIM_MODIFY) == 1);
            assert!(updates(&inbox).is_empty(), "no icon: the loop is not told there is one");

            hook.refuse.store(false, Ordering::Relaxed);
            // SAFETY: posts to our own window.
            unsafe { PostMessageW(Some(hwnd), taskbar_created(), WPARAM(0), LPARAM(0)) }.expect("posted");
            wait_until("word that it shows", || updates(&inbox) == ["TrayShown(true)"]);
            drop(keys);
            assert_eq!(hook.count(NIM_DELETE), 1);
        }

        #[test]
        fn a_window_asked_for_the_icon_before_it_existed_still_adds_it() {
            let hook = Arc::new(Hook::default());
            let (n, inbox) = inbox();
            let shared = Arc::new(Shared::for_test(hook.clone()));
            // The ask comes first, as the player's does while the window is still being made.
            shared.add_tray();
            let keys = crate::media_keys::start_in_shared(n.clone(), status_report(n), shared).expect("the message window starts");
            wait_until("the add", || hook.count(NIM_ADD) == 1);
            wait_until("word that it shows", || updates(&inbox) == ["TrayShown(true)"]);
            drop(keys);
        }

        #[test]
        fn the_tooltip_follows_what_is_heard_and_changes_only_with_it() {
            let hook = Arc::new(Hook::default());
            let (keys, inbox, _) = window(&hook);
            keys.add_tray();
            wait_until("the add", || hook.count(NIM_ADD) == 1);
            let tips = || hook.calls.lock().unwrap().iter().filter(|c| c.message == NIM_MODIFY.0 && c.flags & NIF_TIP.0 != 0).map(|c| c.tip.clone()).collect::<Vec<_>>();

            // A song, paused, then played on and seeked: the overlay hears each, the tooltip one.
            keys.update(Some(&np("Song 001", "Artist")));
            wait_until("the song's tooltip", || tips() == ["Prestissimo: Song 001, Artist"]);
            let mut paused = np("Song 001", "Artist");
            paused.state = "paused".into();
            keys.update(Some(&paused));
            let mut seeked = np("Song 001", "Artist");
            seeked.position = 90.0;
            keys.update(Some(&seeked));
            // The next song, which comes after the other changes were handled in order.
            keys.update(Some(&np("Song 002", "Artist")));
            wait_until("the next song's tooltip", || tips().len() == 2);
            assert_eq!(tips(), ["Prestissimo: Song 001, Artist", "Prestissimo: Song 002, Artist"], "once per song");
            keys.update(None);
            wait_until("the plain tooltip", || tips().len() == 3);
            assert_eq!(tips()[2], "Prestissimo");
            drop(updates(&inbox));
            drop(keys);
        }

        #[test]
        fn the_image_changes_only_when_the_taskbar_theme_does() {
            let hook = Arc::new(Hook::default());
            let (keys, _inbox, hwnd) = window(&hook);
            keys.add_tray();
            wait_until("the add", || hook.count(NIM_ADD) == 1);
            let images = || hook.calls.lock().unwrap().iter().filter(|c| c.message == NIM_MODIFY.0 && c.flags == NIF_ICON.0).count();
            let colours_changed = |text: &str| {
                let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                // SAFETY: a synchronous send to our own window: the string lives for the call.
                unsafe { SendMessageW(hwnd, WM_SETTINGCHANGE, None, Some(LPARAM(wide.as_ptr() as isize))) };
            };
            colours_changed("ImmersiveColorSet");
            assert_eq!(images(), 0, "the colours changed but the taskbar stayed dark");
            colours_changed("intl");
            hook.light.store(true, Ordering::Relaxed);
            colours_changed("intl");
            assert_eq!(images(), 0, "another setting changed: the theme is not read");
            colours_changed("ImmersiveColorSet");
            assert_eq!(images(), 1, "a light taskbar: the other mark");
            colours_changed("ImmersiveColorSet");
            assert_eq!(images(), 1, "and the same one again changes nothing");
            hook.light.store(false, Ordering::Relaxed);
            colours_changed("ImmersiveColorSet");
            assert_eq!(images(), 2, "back to dark");
            drop(keys);
        }

        #[test]
        fn a_click_on_the_icon_opens_a_window_and_a_right_click_shows_the_menu() {
            let hook = Arc::new(Hook::default());
            *hook.chosen.lock().unwrap() = Some(TrayAction::Next);
            let (keys, inbox, hwnd) = window(&hook);
            keys.add_tray();
            wait_until("the add", || hook.count(NIM_ADD) == 1);
            wait_until("word that it shows", || updates(&inbox) == ["TrayShown(true)"]);
            let callback = hook.last(NIM_ADD).unwrap().callback;
            // As the shell sends them: the event in the low word of lParam, the icon's place in wParam.
            let click = |event: u32, (x, y): (i32, i32)| {
                let place = ((y as u16 as usize) << 16) | (x as u16 as usize);
                // SAFETY: a synchronous send to our own window.
                unsafe { SendMessageW(hwnd, callback, Some(WPARAM(place)), Some(LPARAM(event as isize))) };
            };
            click(NIN_SELECT, (10, 20));
            assert_eq!(updates(&inbox), ["Tray(Open)"], "a click opens a window");
            click(WM_RBUTTONUP, (30, 40));
            assert_eq!(updates(&inbox), ["Tray(Next)"], "a right click shows the menu, and its choice reaches the loop");
            assert_eq!(*hook.menus.lock().unwrap(), [(false, 30, 40)], "the menu opens where the icon is, and offers Play: nothing plays");
            drop(keys);
        }

        #[test]
        fn a_right_click_the_shell_hands_over_while_the_icon_is_busy_opens_the_menu_once_it_is_free() {
            let hook = Arc::new(Hook::default());
            *hook.chosen.lock().unwrap() = Some(TrayAction::Previous);
            let (keys, inbox, _) = window(&hook);
            keys.add_tray();
            wait_until("the add", || hook.count(NIM_ADD) == 1);
            wait_until("word that it shows", || updates(&inbox) == ["TrayShown(true)"]);
            // The next change of the icon, a song's tooltip, is answered with a right click from
            // inside the call, as the shell may while it is waited on: the icon is in use then.
            hook.click_in_next_change.store(true, Ordering::Relaxed);
            keys.update(Some(&np("Song 001", "Artist")));
            let mut heard: Vec<String> = Vec::new();
            wait_until("the menu's choice", || {
                heard.extend(updates(&inbox));
                heard.iter().any(|u| u == "Tray(Previous)")
            });
            let menus = hook.menus.lock().unwrap().clone();
            assert_eq!(menus.len(), 1, "one menu, not lost and not twice");
            assert!(menus[0].0, "it offers Pause: the menu opened after the song was taken in, and it plays");
            drop(keys);
        }

        /// What each balloon the shell was asked for said.
        fn balloons(hook: &Hook) -> Vec<Call> {
            hook.calls.lock().unwrap().iter().filter(|c| c.flags & NIF_INFO.0 != 0).cloned().collect()
        }

        /// A failure nobody may see is said by a balloon from the icon, through the shell as
        /// `Shell_NotifyIconW` with `NIF_INFO`: under the player's name, marked as an error, with the
        /// words. Once per cause while the player runs, and never while a window is attached (which
        /// shows it on its status line, and does not use the cause up).
        #[test]
        fn a_failure_is_said_by_a_balloon_once_per_cause_and_never_with_a_window_attached() {
            use prestissimo_protocol::failure::{CRASHED, MISSING_DLL};
            let hook = Arc::new(Hook::default());
            let (keys, inbox, _) = window(&hook);
            keys.add_tray();
            wait_until("the add", || hook.count(NIM_ADD) == 1);
            wait_until("word that it shows", || updates(&inbox) == ["TrayShown(true)"]);

            assert!(keys.notify(MISSING_DLL, false), "no window: the icon is asked");
            wait_until("the balloon", || balloons(&hook).len() == 1);
            let first = balloons(&hook).remove(0);
            assert_eq!(first.message, NIM_MODIFY.0, "a change of the icon");
            assert_eq!(first.flags, NIF_INFO.0, "only a balloon: its image and tooltip are as they were");
            assert_eq!(first.info, MISSING_DLL);
            assert_eq!(first.info_title, "Prestissimo");
            assert_eq!(first.info_flags, NIIF_ERROR.0, "marked as an error");

            // The same cause again is not said again, nor asked of the icon.
            assert!(!keys.notify(MISSING_DLL, false), "once per cause");
            // With a window attached nothing is said, and the cause is not used up.
            assert!(!keys.notify(CRASHED, true), "a window shows it on its status line");
            // Another cause is said, and so is the one a window had, once none is attached.
            assert!(keys.notify("The engine stopped (engine process ended): press space to resume", false));
            wait_until("the second balloon", || balloons(&hook).len() == 2);
            assert!(keys.notify(CRASHED, false), "the cause a window had is still new");
            wait_until("the third balloon", || balloons(&hook).len() == 3);
            let said: Vec<String> = balloons(&hook).into_iter().map(|c| c.info).collect();
            assert_eq!(said, [MISSING_DLL, "The engine stopped (engine process ended): press space to resume", CRASHED]);
            // None of them touched the tooltip or the image.
            assert_eq!(hook.calls.lock().unwrap().iter().filter(|c| c.message == NIM_MODIFY.0 && c.flags & (NIF_TIP.0 | NIF_ICON.0) != 0).count(), 0);
            drop(keys);
            assert_eq!(hook.count(NIM_DELETE), 1);
        }

        /// A failure that comes before the icon's window exists is said as the window comes up, and
        /// words longer than a balloon holds are cut to it.
        #[test]
        fn a_failure_told_before_the_window_exists_is_said_as_it_comes_up() {
            let hook = Arc::new(Hook::default());
            let (n, inbox) = inbox();
            let shared = Arc::new(Shared::for_test(hook.clone()));
            shared.add_tray();
            let long = "w".repeat(400);
            assert!(shared.notify(&long, false), "no window yet: it waits");
            assert!(balloons(&hook).is_empty());
            let keys = crate::media_keys::start_in_shared(n.clone(), status_report(n), shared).expect("the message window starts");
            wait_until("the balloon", || balloons(&hook).len() == 1);
            wait_until("word that it shows", || updates(&inbox) == ["TrayShown(true)"]);
            let said = balloons(&hook).remove(0).info;
            assert_eq!(said.encode_utf16().count(), crate::tray::BALLOON_UNITS, "cut to what a balloon holds");
            assert!(said.chars().all(|c| c == 'w'));
            drop(keys);
        }

        /// A failure told while the icon does not show (Explorer is not up as the player starts at
        /// sign-in, or the add was refused) is not lost: it waits, once however often it is told, and
        /// is said the moment the icon shows, and only then is its cause used up.
        #[test]
        fn a_failure_told_while_the_icon_does_not_show_is_said_when_it_does() {
            use prestissimo_protocol::failure::{CRASHED, MISSING_DLL};
            let hook = Arc::new(Hook::default());
            hook.refuse.store(true, Ordering::Relaxed);
            let (keys, inbox, hwnd) = window(&hook);
            keys.add_tray();
            wait_until("the refused add", || hook.count(NIM_ADD) == 1);
            assert!(keys.notify(MISSING_DLL, false), "asked, with no icon to say it by");
            assert!(!keys.notify(MISSING_DLL, false), "it waits already");
            assert!(keys.notify(CRASHED, false), "another cause waits too");

            // Explorer comes up and tells every top-level window: the icon is added, and says what it
            // could not. Window messages come in the order they were posted, so the notice was seen
            // (and had nothing to say it by) before this.
            hook.refuse.store(false, Ordering::Relaxed);
            // SAFETY: posts to our own window.
            unsafe { PostMessageW(Some(hwnd), taskbar_created(), WPARAM(0), LPARAM(0)) }.expect("posted");
            wait_until("both balloons", || balloons(&hook).len() == 2);
            let said: Vec<String> = balloons(&hook).into_iter().map(|c| c.info).collect();
            assert_eq!(said, [MISSING_DLL, CRASHED], "in the order they were told, once each");
            // The icon was there before either balloon was.
            let calls = hook.messages();
            let second_add = calls.iter().rposition(|m| *m == NIM_ADD.0).expect("the icon was added");
            let first_balloon = hook.calls.lock().unwrap().iter().position(|c| c.flags & NIF_INFO.0 != 0).expect("a balloon");
            assert!(first_balloon > second_add, "the balloon came after the add: {calls:?}");
            wait_until("word that it shows", || updates(&inbox).contains(&"TrayShown(true)".to_owned()));

            // Said now: used up.
            assert!(!keys.notify(MISSING_DLL, false), "once per cause, once it was said");
            assert!(!keys.notify(CRASHED, false));
            drop(keys);
            assert_eq!(balloons(&hook).len(), 2, "no balloon came twice");
        }

        /// A balloon the shell refuses while the icon shows is not used up either: it waits for the
        /// icon to be added again, as it is when Explorer restarts.
        #[test]
        fn a_balloon_the_shell_refuses_is_said_again_when_the_icon_comes_back() {
            use prestissimo_protocol::failure::MISSING_DLL;
            let hook = Arc::new(Hook::default());
            let (keys, inbox, hwnd) = window(&hook);
            keys.add_tray();
            wait_until("the add", || hook.count(NIM_ADD) == 1);
            wait_until("word that it shows", || updates(&inbox) == ["TrayShown(true)"]);
            hook.refuse.store(true, Ordering::Relaxed);
            assert!(keys.notify(MISSING_DLL, false));
            wait_until("the refused balloon", || balloons(&hook).len() == 1);
            hook.refuse.store(false, Ordering::Relaxed);
            // Explorer restarted: the icon comes back, and says it again.
            // SAFETY: posts to our own window.
            unsafe { PostMessageW(Some(hwnd), taskbar_created(), WPARAM(0), LPARAM(0)) }.expect("posted");
            wait_until("the balloon again", || balloons(&hook).len() == 2);
            assert_eq!(balloons(&hook)[1].info, MISSING_DLL);
            assert!(!keys.notify(MISSING_DLL, false), "said now");
            drop(keys);
        }

        /// Words wait in the order they were asked, and a look at what waits stops at a balloon the
        /// shell refuses: the words behind it wait with it, untried, and the messages of words asked
        /// before that look find nothing to do, so the shell is asked for one balloon per look. New
        /// words bring one more look, from the front, which stops there again. The icon added again
        /// says all that waits, in the order it was asked.
        #[test]
        fn words_behind_a_refused_balloon_wait_until_the_icon_comes_back_or_new_words_are_asked() {
            use crate::media_keys::start_in_shared;
            use prestissimo_protocol::failure::{CRASHED, MISSING_DLL};
            const STOPPED: &str = "The engine stopped (engine process ended): press space to resume";
            let hook = Arc::new(Hook::default());
            hook.refuse_balloons.store(true, Ordering::Relaxed);
            // Asked from another thread once the window is published, before its thread looks at what
            // was asked before it existed: each request posts its message, and that look comes first.
            let shared = Shared::for_test(hook.clone()).on_published(|shared| {
                std::thread::scope(|s| {
                    s.spawn(|| {
                        shared.add_tray();
                        shared.notify(MISSING_DLL, false);
                        shared.notify(CRASHED, false);
                    });
                })
            });
            let (n, inbox) = inbox();
            let keys = start_in_shared(n.clone(), status_report(n), Arc::new(shared)).expect("the message window starts");
            let hwnd = HWND(keys.window().expect("the window exists once start returns") as *mut core::ffi::c_void);
            // That look adds the icon, tries the first words, is refused, and stops: the second words
            // are not tried, and neither message tries anything again.
            wait_until("word that it shows", || updates(&inbox) == ["TrayShown(true)"]);
            wait_until("the refused balloon", || balloons(&hook).len() == 1);

            // New words: one more look, which tries the first words again and stops there again.
            assert!(keys.notify(STOPPED, false), "new words");
            wait_until("the first words tried again", || balloons(&hook).len() == 2);
            let tried: Vec<String> = balloons(&hook).into_iter().map(|c| c.info).collect();
            assert_eq!(tried, [MISSING_DLL, MISSING_DLL], "only the first words, once per look");
            assert!(!keys.notify(CRASHED, false), "the second words still wait");

            // Explorer restarts, and the shell takes balloons: the icon comes back and says all that
            // waits, in order.
            hook.refuse_balloons.store(false, Ordering::Relaxed);
            // SAFETY: posts to our own window.
            unsafe { PostMessageW(Some(hwnd), taskbar_created(), WPARAM(0), LPARAM(0)) }.expect("posted");
            wait_until("all that waits", || balloons(&hook).len() == 5);
            for said in [MISSING_DLL, CRASHED, STOPPED] {
                assert!(!keys.notify(said, false), "said now: {said}");
            }
            drop(keys);
            let said: Vec<String> = balloons(&hook).into_iter().map(|c| c.info).collect();
            assert_eq!(said, [MISSING_DLL, MISSING_DLL, MISSING_DLL, CRASHED, STOPPED], "nothing tried twice in one look");
        }

        /// Asks for the icon and a balloon from another thread at each moment of the window's start,
        /// many times: before the window exists, just after it is published and before its thread
        /// looks at what was asked before it existed (a request made then is seen both by that look
        /// and as the message it posted), while it starts, and once it is up. Each request is taken
        /// once, so the shell is asked exactly what one request needs: one add (and its change, when
        /// the add is refused), and one balloon once the icon shows, whether the shell takes it or not.
        #[test]
        fn a_request_made_as_the_window_starts_is_taken_once() {
            use crate::media_keys::start_in_shared;
            use prestissimo_protocol::failure::MISSING_DLL;

            /// When the requests are made.
            #[derive(Clone, Copy, Debug)]
            enum When {
                BeforeTheWindow,
                AsItIsPublished,
                WhileItStarts,
                OnceItIsUp,
            }
            /// What the shell takes.
            #[derive(Clone, Copy, Debug)]
            enum Takes {
                Nothing,
                AllButBalloons,
                Everything,
            }
            fn ask(shared: &Shared) {
                shared.add_tray();
                shared.notify(MISSING_DLL, false);
            }

            for round in 0..20 {
                for when in [When::BeforeTheWindow, When::AsItIsPublished, When::WhileItStarts, When::OnceItIsUp] {
                    for takes in [Takes::Nothing, Takes::AllButBalloons, Takes::Everything] {
                        let hook = Arc::new(Hook::default());
                        hook.refuse.store(matches!(takes, Takes::Nothing), Ordering::Relaxed);
                        hook.refuse_balloons.store(matches!(takes, Takes::AllButBalloons), Ordering::Relaxed);
                        let mut shared = Shared::for_test(hook.clone());
                        if let When::AsItIsPublished = when {
                            // Asked from another thread while the window's thread waits for it.
                            shared = shared.on_published(|shared| {
                                std::thread::scope(|s| {
                                    s.spawn(|| ask(shared));
                                })
                            });
                        }
                        let shared = Arc::new(shared);
                        if let When::BeforeTheWindow = when {
                            ask(&shared);
                        }
                        let racer = matches!(when, When::WhileItStarts).then(|| {
                            let shared = shared.clone();
                            std::thread::spawn(move || {
                                let deadline = Instant::now() + Duration::from_secs(5);
                                while !shared.has_window() {
                                    assert!(Instant::now() < deadline, "gave up waiting for the window");
                                    std::thread::yield_now();
                                }
                                ask(&shared);
                            })
                        });
                        let (n, inbox) = inbox();
                        let keys = start_in_shared(n.clone(), status_report(n), shared.clone()).expect("the message window starts");
                        if let Some(racer) = racer {
                            racer.join().expect("the requests were made");
                        }
                        if let When::OnceItIsUp = when {
                            ask(&shared);
                        }
                        // Every request was posted before the thread is told to end, and is handled
                        // before it ends.
                        drop(keys);
                        let (calls, said, heard): (&[u32], usize, &[&str]) = match takes {
                            // No icon: the add and its change, once, and no balloon without an icon.
                            Takes::Nothing => (&[NIM_ADD.0, NIM_MODIFY.0], 0, &[]),
                            Takes::AllButBalloons | Takes::Everything => (&[NIM_ADD.0, NIM_SETVERSION.0, NIM_MODIFY.0, NIM_DELETE.0], 1, &["TrayShown(true)"]),
                        };
                        let context = format!("round {round}, asked {when:?}, the shell takes {takes:?}");
                        assert_eq!(hook.messages(), calls, "{context}");
                        assert_eq!(balloons(&hook).len(), said, "{context}");
                        assert_eq!(updates(&inbox), heard, "{context}");
                    }
                }
            }
        }

        /// An icon that does not show says nothing: there is no balloon without it.
        #[test]
        fn an_icon_that_does_not_show_says_nothing() {
            let hook = Arc::new(Hook::default());
            let mut icon = crate::tray::Icon::new(HWND::default(), hook.clone(), 0x8003);
            assert!(!icon.balloon("Prestissimo", "A DLL that Prestissimo needs is missing."));
            assert!(hook.calls.lock().unwrap().is_empty(), "the shell was not asked");
        }

        #[test]
        fn an_icon_that_comes_back_after_smtc_gave_up_has_the_next_pass_tell_the_window_what_is_heard() {
            let hook = Arc::new(Hook::default());
            hook.refuse.store(true, Ordering::Relaxed);
            let (keys, inbox, hwnd) = window(&hook);
            keys.add_tray();
            wait_until("the first try", || hook.count(NIM_ADD) == 1);
            // A song: SMTC (made to fail in this test) gives up on it, and no icon shows. From
            // then on a pass forwards nothing, so what the window last had can fall behind.
            keys.update(Some(&np("Song 001", "Artist")));
            let mut heard: Vec<String> = Vec::new();
            wait_until("SMTC giving up", || {
                heard.extend(updates(&inbox));
                heard.iter().any(|u| u.starts_with("Status("))
            });
            assert!(!keys.resync_pending(), "nothing to say again yet");

            hook.refuse.store(false, Ordering::Relaxed);
            // SAFETY: posts to our own window.
            unsafe { PostMessageW(Some(hwnd), taskbar_created(), WPARAM(0), LPARAM(0)) }.expect("posted");
            wait_until("word that the icon shows", || {
                heard.extend(updates(&inbox));
                heard.iter().any(|u| u == "TrayShown(true)")
            });
            assert!(keys.resync_pending(), "the next pass tells the window what is heard, changed or not");
            keys.update(Some(&np("Song 001", "Artist")));
            assert!(!keys.resync_pending(), "and does so once");
            drop(keys);
        }
    }
}
