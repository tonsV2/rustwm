//! Keybinding state machine.
//!
//! Decides which key events the compositor consumes and which reach
//! clients. Pure logic with no Smithay types, so it can be unit tested.

use std::collections::HashSet;

use crate::{desktops::Desktop, layout::Direction};

/// The keys the bindings care about, already translated from keysyms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Super,
    Alt,
    /// Tab, or Shift+Tab (ISO_Left_Tab).
    Tab,
    Escape,
    Arrow(Direction),
    Backspace,
    Delete,
    Home,
    End,
    F4,
    Return,
    Space,
    Print,
    /// A letter key, lowercase: `'l'` for Super+l.
    Char(char),
    /// A digit key on the top row, 1 to 9.
    Digit(u8),
    /// One of the XF86Switch_VT_* keysyms, which the default keymap
    /// produces for Ctrl+Alt+F1..F12.
    SwitchVt(i32),
    /// A brightness or volume key, bound to an outside command.
    Command(Command),
    Other,
}

impl Key {
    /// The outside command the key runs, whatever the modifiers.
    pub fn outside_command(self) -> Option<Command> {
        match self {
            Key::Command(command) => Some(command),
            _ => None,
        }
    }
}

/// Brightness and volume keys. The compositor has no audio or power logic of
/// its own; each runs a configurable outside command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Command {
    BrightnessUp,
    BrightnessDown,
    VolumeUp,
    VolumeDown,
    VolumeMute,
    MicMute,
}

impl Command {
    /// Whether holding the key runs the command again at the key repeat
    /// rate. Toggles do not repeat, or a held key would flip back and forth.
    pub fn repeats(self) -> bool {
        !matches!(self, Command::VolumeMute | Command::MicMute)
    }
}

/// What a screenshot taken at once shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shot {
    /// The output under the pointer (Shift+Print).
    Screen,
    /// The focused window (Alt+Print).
    Window,
}

/// Applications started with a Super shortcut, each through a configurable
/// command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum App {
    Terminal,
    FileManager,
    Browser,
    Lock,
}

impl App {
    /// The app Super plus `key` starts.
    pub fn for_key(key: Key) -> Option<Self> {
        match key {
            Key::Return => Some(App::Terminal),
            Key::Char('f') => Some(App::FileManager),
            Key::Char('b') => Some(App::Browser),
            Key::Char('l') => Some(App::Lock),
            _ => None,
        }
    }
}

/// Modifier state after the current key event was applied.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub logo: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
}

/// A window-management action triggered by a key event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Open the overview, or close it if it is open (a Super tap).
    ToggleOverview,
    /// Zoom the open overview out to all desktops (a second Super tap right
    /// after the one that opened it).
    ZoomOverview,
    /// Close the overview without doing anything (Escape).
    CloseOverview,
    /// Focus the highlighted window or start the highlighted search result
    /// in the overview (Return).
    OverviewActivate,
    /// Move the overview's highlight.
    OverviewMove(Direction),
    /// Edit the overview's search text.
    OverviewEdit(Edit),
    /// Add the key's character to the overview's search. The caller reads
    /// the character from the key.
    OverviewType,
    /// Snap the focused window. `first_in_hold` is true for the first arrow
    /// pressed since Super went down.
    Snap {
        direction: Direction,
        first_in_hold: bool,
    },
    /// Move the Alt+Tab highlight to the next (less recently used) window,
    /// or the previous one.
    Switch {
        forward: bool,
    },
    /// Move the Alt+Tab highlight a row down or up the switcher's grid.
    SwitchRow {
        down: bool,
    },
    FinishSwitch,
    /// Close the switcher and keep the current window.
    CancelSwitch,
    /// Change to another virtual terminal (DRM backend only).
    SwitchVt(i32),
    /// Run the outside command bound to a brightness or volume key.
    Run(Command),
    /// Save a screenshot at once.
    Screenshot(Shot),
    /// Freeze the screen to select what to save on it: an area
    /// (Super+Shift+s), or as the last time (Print).
    ScreenshotOverlay {
        area: bool,
    },
    /// Save what the screenshot overlay has selected (Return, Space).
    ScreenshotConfirm,
    /// Move the selected area in the screenshot overlay one step (the
    /// press of an arrow key), a bigger one with Shift.
    ScreenshotMove {
        direction: Direction,
        far: bool,
    },
    /// Close the screenshot overlay without a picture (Escape).
    ScreenshotCancel,
    /// Highlight the share picker's next choice, or the previous one (Tab,
    /// Right and Left).
    SharePickMove {
        forward: bool,
    },
    /// Move the share picker's highlight a row down or up.
    SharePickRow {
        down: bool,
    },
    /// Share the highlighted choice (Return).
    SharePickConfirm,
    /// Close the share picker and share nothing (Escape).
    SharePickCancel,
    /// Start an application with a Super shortcut.
    Spawn(App),
    /// Ask the focused window to close (Super+q).
    Close,
    /// Minimize the focused window (Super+h).
    Minimize,
    /// Show another desktop (Super+1 to Super+9, Ctrl+Super+Left and
    /// Ctrl+Super+Right).
    SwitchDesktop(Desktop),
    /// Show which desktop this is without switching (Ctrl+Super+Left on the
    /// first desktop, Ctrl+Super+Right on the last).
    ShowDesktopIndicator,
    /// Move the focused window to another desktop (Super+Shift+1 to
    /// Super+Shift+9).
    MoveToDesktop(Desktop),
    /// Move the focused window to the output on its right, or left
    /// (Super+Shift+Right and Super+Shift+Left).
    MoveToOutput {
        right: bool,
    },
    /// Pin the focused window to every desktop, or unpin it (Super+p).
    TogglePin,
    /// Group the snapped windows on screen (Super+g).
    Group,
    /// Take the focused window out of its group (Super+Shift+g).
    Ungroup,
    /// Focus the next (or previous) window of the focused window's group.
    CycleGroup {
        forward: bool,
    },
    /// Turn the night light off until morning at night, or on until morning
    /// by day (Super+n).
    ToggleNightLight,
    /// Turn the focused window's keyboard shortcuts inhibitor off, or on
    /// again (Super+Escape).
    ToggleShortcutsInhibit,
    /// Stop the compositor. On real hardware this is the way out when
    /// something goes wrong.
    Quit,
    /// Select the end-session dialog's next button, or the previous one
    /// (Tab and the arrow keys).
    DialogMove {
        forward: bool,
    },
    /// Press the dialog's selected button (Return).
    DialogPress,
    /// Close the dialog without acting (Escape).
    DialogCancel,
}

/// An edit of the overview's search text at its caret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    /// Delete the character before the caret (Backspace).
    Backspace,
    /// Delete the character after the caret (Delete).
    Delete,
    /// Delete back to the start of the word (Ctrl+Backspace, Ctrl+w).
    DeleteWordBack,
    /// Delete forward to the end of the word (Ctrl+Delete).
    DeleteWordForward,
    /// Delete everything (Ctrl+u, or Escape with text).
    Clear,
    Left,
    Right,
    /// To the start of the word (Ctrl+Left).
    WordLeft,
    /// To the end of the word (Ctrl+Right).
    WordRight,
    Home,
    End,
}

impl Action {
    /// Whether holding the key repeats the action at the key repeat rate.
    /// Toggles do not repeat, or a held key would flip back and forth, and
    /// neither does a screenshot or anything that closes the overview. A
    /// held arrow in the screenshot overlay glides the area instead
    /// (`screenshot/glide.rs`).
    pub fn repeats(self) -> bool {
        match self {
            Action::Run(command) => command.repeats(),
            Action::OverviewMove(_) | Action::OverviewEdit(_) | Action::OverviewType => true,
            _ => false,
        }
    }
}

/// What to do with one key event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    /// Whether the event is passed on to the focused client.
    pub forward: bool,
    pub action: Option<Action>,
}

impl Outcome {
    fn forward(action: Option<Action>) -> Self {
        Self {
            forward: true,
            action,
        }
    }

    fn intercept(action: Option<Action>) -> Self {
        Self {
            forward: false,
            action,
        }
    }
}

/// How long after the Super tap that opened the overview, in milliseconds, a
/// second one still zooms it out rather than closing it.
const DOUBLE_TAP: u32 = 300;

#[derive(Debug, Default)]
pub struct Bindings {
    /// Super is down and nothing else has happened since, so releasing it
    /// toggles the overview. Deciding on release avoids any timeout.
    super_tap: bool,
    /// When a Super tap last opened the overview, until any other key or a
    /// button is pressed.
    opened_at: Option<u32>,
    /// The time of the key event in milliseconds, which may wrap around. The
    /// caller sets this before each key.
    pub time: u32,
    /// No arrow has been pressed yet in the current Super hold.
    first_in_hold: bool,
    /// Keycodes whose press was consumed. Their release must be consumed
    /// too, or clients would see a release without a press.
    suppressed: HashSet<u32>,
    /// Whether an Alt+Tab switch is in progress. The caller sets this before
    /// each key, since a switch can also end outside the bindings, for
    /// example when a click focuses a window.
    pub switching: bool,
    /// Whether the focused window is in a group. The caller sets this
    /// before each key; Super+Tab reaches the client otherwise.
    pub grouped: bool,
    /// Whether the screen is locked. The caller sets this before each key.
    /// While locked, every key goes to the lock screen except the ones in
    /// [`locked_action`].
    pub locked: bool,
    /// Whether the overview is open. The caller sets this before each key.
    /// While open, no key reaches a window: they type into the search, move
    /// the highlight, are Super shortcuts, or are the few in
    /// [`overview_action`].
    pub overview: bool,
    /// Whether the overview's search has text. The caller sets this before
    /// each key; with text, Left, Right and Escape work on the text.
    pub overview_text: bool,
    /// Whether the overview is zoomed out to all desktops. The caller sets
    /// this before each key; the digits then pick a desktop.
    pub overview_desktops: bool,
    /// The desktop shown. The caller sets this before each key;
    /// Ctrl+Super+Left and Ctrl+Super+Right go to the ones next to it.
    pub desktop: Desktop,
    /// Whether a menu of the panel, open in front of the overview, has the
    /// keyboard. The caller sets this before each key. While it does, keys
    /// go to the menu instead of the overview, except the ones in
    /// [`menu_action`] and the Super tap.
    pub overview_menu: bool,
    /// Whether the end-session dialog takes the keys. The caller sets this
    /// before each key. While it does, no key reaches a window and the
    /// Super shortcuts are off; only the keys in [`dialog_action`] work.
    pub dialog: bool,
    /// Whether the screenshot overlay takes the keys. The caller sets this
    /// before each key. As with the dialog, no key reaches a window and only
    /// the keys in [`screenshot_action`] work.
    pub screenshot: bool,
    /// Whether the share picker takes the keys. The caller sets this before
    /// each key. As with the dialog, no key reaches a window and only the
    /// keys in [`share_action`] work.
    pub share: bool,
    /// Whether the focused window inhibits rustwm's shortcuts, as a virtual
    /// machine does. The caller sets this before each key. While set, every
    /// key reaches the window except the ones in [`inhibited_action`].
    pub inhibited: bool,
    /// Whether the focused window has a shortcuts inhibitor, active or not,
    /// so that Super+Escape has one to turn off or on. The caller sets this
    /// before each key; without one, Super+Escape reaches the window.
    pub has_inhibitor: bool,
}

impl Bindings {
    pub fn key(&mut self, keycode: u32, key: Key, pressed: bool, mods: Mods) -> Outcome {
        if pressed {
            self.press(keycode, key, mods)
        } else {
            self.release(keycode, key)
        }
    }

    /// Drops the press of `keycode` without any action or reaching a
    /// client, such as a key that woke a dark screen, and its release
    /// later.
    pub fn swallow(&mut self, keycode: u32) -> Outcome {
        self.super_tap = false;
        self.opened_at = None;
        self.suppressed.insert(keycode);
        Outcome::intercept(None)
    }

    /// A pointer button press while Super is held means Super was used as a
    /// modifier, so it must not open the overview on release.
    pub fn pointer_button(&mut self) {
        self.super_tap = false;
        self.opened_at = None;
    }

    fn press(&mut self, keycode: u32, key: Key, mods: Mods) -> Outcome {
        if key != Key::Super {
            self.opened_at = None;
        }
        if self.locked {
            self.super_tap = false;
            return self.consume(keycode, locked_action(key));
        }
        if self.dialog {
            // Super is taken too, so its release does not open the overview.
            self.super_tap = false;
            self.suppressed.insert(keycode);
            return Outcome::intercept(dialog_action(key, mods));
        }
        if self.screenshot {
            self.super_tap = false;
            self.suppressed.insert(keycode);
            return Outcome::intercept(screenshot_action(key, mods));
        }
        if self.share {
            self.super_tap = false;
            self.suppressed.insert(keycode);
            return Outcome::intercept(share_action(key, mods));
        }
        if self.inhibited {
            // Super goes to the window, so its release must not open the
            // overview.
            self.super_tap = false;
            return self.consume(keycode, inhibited_action(key, mods));
        }
        if key == Key::Super {
            self.super_tap = !(mods.ctrl || mods.alt || mods.shift);
            self.first_in_hold = true;
            return Outcome::forward(None);
        }
        self.super_tap = false;
        if self.overview && self.overview_menu {
            return self.consume(keycode, menu_action(key, mods));
        }
        let ctrl_super = mods.ctrl && mods.logo && !mods.alt && !mods.shift;
        if ctrl_super && let Key::Arrow(direction @ (Direction::Left | Direction::Right)) = key {
            // Taken at the first and last desktop too, or the window would
            // get the key only there.
            self.suppressed.insert(keycode);
            let desktop = if direction == Direction::Left {
                self.desktop.previous()
            } else {
                self.desktop.next()
            };
            let action = desktop.map_or(Action::ShowDesktopIndicator, Action::SwitchDesktop);
            return Outcome::intercept(Some(action));
        }
        if self.overview {
            self.suppressed.insert(keycode);
            let action = self
                .super_shortcut(key, mods)
                .or_else(|| self.desktop_digit(key, mods))
                .or_else(|| overview_action(key, mods, self.overview_text));
            return Outcome::intercept(action);
        }
        if let Some(action) = self.super_shortcut(key, mods) {
            return self.consume(keycode, Some(action));
        }
        if self.has_inhibitor && is_super_escape(key, mods) {
            return self.consume(keycode, Some(Action::ToggleShortcutsInhibit));
        }

        let action = match key {
            Key::Tab if mods.alt && !mods.logo && !mods.ctrl => Some(Action::Switch {
                forward: !mods.shift,
            }),
            Key::Tab if mods.logo && !mods.alt && !mods.ctrl && self.grouped => {
                Some(Action::CycleGroup {
                    forward: !mods.shift,
                })
            }
            Key::Arrow(Direction::Up) if self.switching => Some(Action::SwitchRow { down: false }),
            Key::Arrow(Direction::Down) if self.switching => Some(Action::SwitchRow { down: true }),
            Key::Arrow(direction) if self.switching => Some(Action::Switch {
                forward: direction == Direction::Right,
            }),
            Key::Escape if self.switching => Some(Action::CancelSwitch),
            Key::F4 if mods.alt && !mods.ctrl && !mods.logo && !mods.shift => Some(Action::Close),
            Key::Backspace if mods.ctrl && mods.alt && !mods.logo && !mods.shift => {
                Some(Action::Quit)
            }
            Key::SwitchVt(vt) => Some(Action::SwitchVt(vt)),
            Key::Print => print_action(mods),
            // With any modifiers, and while switching, since these keys
            // mean nothing else.
            Key::Command(command) => Some(Action::Run(command)),
            _ => None,
        };
        self.consume(keycode, action)
    }

    /// What Super plus `key`, with or without Shift, does: snap, close,
    /// minimize, pin, group, change desktop, select a screenshot or start an
    /// app. These work the same on the desktop and in the overview.
    fn super_shortcut(&mut self, key: Key, mods: Mods) -> Option<Action> {
        if !mods.logo || mods.alt || mods.ctrl {
            return None;
        }
        match key {
            Key::Arrow(direction) if !mods.shift => {
                let first_in_hold = self.first_in_hold;
                self.first_in_hold = false;
                Some(Action::Snap {
                    direction,
                    first_in_hold,
                })
            }
            Key::Arrow(Direction::Left) => Some(Action::MoveToOutput { right: false }),
            Key::Arrow(Direction::Right) => Some(Action::MoveToOutput { right: true }),
            Key::Char('g') if mods.shift => Some(Action::Ungroup),
            Key::Digit(n) if mods.shift => Desktop::from_number(n).map(Action::MoveToDesktop),
            Key::Char('s') if mods.shift => Some(Action::ScreenshotOverlay { area: true }),
            _ if mods.shift => None,
            key => super_action(key),
        }
    }

    fn desktop_digit(&self, key: Key, mods: Mods) -> Option<Action> {
        match key {
            Key::Digit(n) if self.overview_desktops && mods == Mods::default() => {
                Desktop::from_number(n).map(Action::SwitchDesktop)
            }
            _ => None,
        }
    }

    /// Intercepts a press that triggers `action`, and remembers to intercept
    /// its release too. Presses without an action reach the client.
    fn consume(&mut self, keycode: u32, action: Option<Action>) -> Outcome {
        match action {
            Some(action) => {
                self.suppressed.insert(keycode);
                Outcome::intercept(Some(action))
            }
            None => Outcome::forward(None),
        }
    }

    fn release(&mut self, keycode: u32, key: Key) -> Outcome {
        if self.suppressed.remove(&keycode) {
            return Outcome::intercept(None);
        }
        if self.locked {
            return Outcome::forward(None);
        }
        // Focus can move to an inhibiting window while Super is held; its
        // release then belongs to that window.
        if self.inhibited {
            self.super_tap = false;
        }
        let action = match key {
            Key::Super if std::mem::take(&mut self.super_tap) => Some(self.tap_action()),
            Key::Alt => Some(Action::FinishSwitch),
            _ => None,
        };
        Outcome::forward(action)
    }

    fn tap_action(&mut self) -> Action {
        let opened_at = self.opened_at.take();
        if !self.overview {
            self.opened_at = Some(self.time);
            return Action::ToggleOverview;
        }
        match opened_at {
            Some(at) if self.time.wrapping_sub(at) <= DOUBLE_TAP => Action::ZoomOverview,
            _ => Action::ToggleOverview,
        }
    }
}

/// What Print does: alone it opens the screenshot overlay, with just Shift or
/// just Alt it takes a screenshot at once.
fn print_action(mods: Mods) -> Option<Action> {
    let Mods {
        logo,
        alt,
        ctrl,
        shift,
    } = mods;
    match (shift, alt) {
        _ if logo || ctrl => None,
        (false, false) => Some(Action::ScreenshotOverlay { area: false }),
        (true, false) => Some(Action::Screenshot(Shot::Screen)),
        (false, true) => Some(Action::Screenshot(Shot::Window)),
        (true, true) => None,
    }
}

/// What Super plus `key`, with no other modifier, does.
fn super_action(key: Key) -> Option<Action> {
    if let Some(app) = App::for_key(key) {
        return Some(Action::Spawn(app));
    }
    match key {
        Key::Char('q') => Some(Action::Close),
        Key::Char('h') => Some(Action::Minimize),
        Key::Char('p') => Some(Action::TogglePin),
        Key::Char('g') => Some(Action::Group),
        Key::Char('n') => Some(Action::ToggleNightLight),
        Key::Digit(n) => Desktop::from_number(n).map(Action::SwitchDesktop),
        _ => None,
    }
}

/// What a key does while the overview is open. Keys with a letter or symbol
/// type into the search, which edits like a text field: Ctrl with
/// Backspace, Delete, Left and Right works on words, Ctrl+w and Ctrl+u
/// delete a word and the line as in a shell. With `text` in the field, Left
/// and Right move the caret and Escape clears the text; otherwise they move
/// the highlight and close the overview. The Super shortcuts are handled
/// before this, in [`Bindings::super_shortcut`]. Other Ctrl, Alt and Super
/// combinations do nothing, except the ones that work everywhere:
/// Ctrl+Alt+Backspace, the virtual terminal keys and the brightness and
/// volume keys.
fn overview_action(key: Key, mods: Mods, text: bool) -> Option<Action> {
    let plain = !(mods.ctrl || mods.alt || mods.logo);
    let ctrl = mods.ctrl && !(mods.alt || mods.logo);
    let edit = |edit: Edit| Some(Action::OverviewEdit(edit));
    match key {
        Key::SwitchVt(vt) => Some(Action::SwitchVt(vt)),
        Key::Print => print_action(mods),
        Key::Command(command) => Some(Action::Run(command)),
        Key::Backspace if mods.ctrl && mods.alt => Some(Action::Quit),
        Key::Backspace if ctrl => edit(Edit::DeleteWordBack),
        Key::Delete if ctrl => edit(Edit::DeleteWordForward),
        Key::Arrow(Direction::Left) if ctrl => edit(Edit::WordLeft),
        Key::Arrow(Direction::Right) if ctrl => edit(Edit::WordRight),
        Key::Char('w') if ctrl => edit(Edit::DeleteWordBack),
        Key::Char('u') if ctrl => edit(Edit::Clear),
        _ if !plain => None,
        Key::Escape if text => edit(Edit::Clear),
        Key::Escape => Some(Action::CloseOverview),
        Key::Return => Some(Action::OverviewActivate),
        Key::Arrow(Direction::Left) if text => edit(Edit::Left),
        Key::Arrow(Direction::Right) if text => edit(Edit::Right),
        Key::Arrow(direction) => Some(Action::OverviewMove(direction)),
        Key::Tab if mods.shift => Some(Action::OverviewMove(Direction::Left)),
        Key::Tab => Some(Action::OverviewMove(Direction::Right)),
        Key::Backspace => edit(Edit::Backspace),
        Key::Delete => edit(Edit::Delete),
        Key::Home => edit(Edit::Home),
        Key::End => edit(Edit::End),
        Key::Char(_) | Key::Digit(_) | Key::Space | Key::Other => Some(Action::OverviewType),
        Key::Super | Key::Alt | Key::F4 => None,
    }
}

/// What a key does while a menu of the panel has the keyboard in front of
/// the overview: only the keys that work everywhere do anything, and the
/// menu gets the rest.
fn menu_action(key: Key, mods: Mods) -> Option<Action> {
    match key {
        Key::Backspace if mods.ctrl && mods.alt => Some(Action::Quit),
        Key::SwitchVt(vt) => Some(Action::SwitchVt(vt)),
        Key::Print => print_action(mods),
        Key::Command(command) => Some(Action::Run(command)),
        _ => None,
    }
}

/// What a key does while the end-session dialog takes the keys: Return
/// presses the selected button, Escape cancels, Tab and the arrow keys move
/// between the buttons. As everywhere, `Ctrl+Alt+Backspace` quits at once,
/// and the virtual terminal, brightness and volume keys work. Everything
/// else does nothing.
fn dialog_action(key: Key, mods: Mods) -> Option<Action> {
    let forward = |forward: bool| Some(Action::DialogMove { forward });
    match key {
        Key::Backspace if mods.ctrl && mods.alt => Some(Action::Quit),
        Key::SwitchVt(vt) => Some(Action::SwitchVt(vt)),
        Key::Print => print_action(mods),
        Key::Command(command) => Some(Action::Run(command)),
        _ if mods.ctrl || mods.alt || mods.logo => None,
        Key::Escape => Some(Action::DialogCancel),
        Key::Return => Some(Action::DialogPress),
        Key::Tab => forward(!mods.shift),
        Key::Arrow(Direction::Right | Direction::Down) => forward(true),
        Key::Arrow(Direction::Left | Direction::Up) => forward(false),
        _ => None,
    }
}

/// What a key does while the screenshot overlay takes the keys: Return and
/// Space save the selection, the arrow keys move the area and Escape
/// cancels. As everywhere,
/// `Ctrl+Alt+Backspace` quits at once, and the virtual terminal, brightness
/// and volume keys work. Everything else does nothing.
fn screenshot_action(key: Key, mods: Mods) -> Option<Action> {
    match key {
        Key::Backspace if mods.ctrl && mods.alt => Some(Action::Quit),
        Key::SwitchVt(vt) => Some(Action::SwitchVt(vt)),
        Key::Command(command) => Some(Action::Run(command)),
        _ if mods.ctrl || mods.alt || mods.logo => None,
        Key::Return | Key::Space => Some(Action::ScreenshotConfirm),
        Key::Arrow(direction) => Some(Action::ScreenshotMove {
            direction,
            far: mods.shift,
        }),
        Key::Escape => Some(Action::ScreenshotCancel),
        _ => None,
    }
}

/// What a key does while the share picker takes the keys: Tab and the arrow
/// keys move the highlight, Return shares it and Escape declines. As
/// everywhere, `Ctrl+Alt+Backspace` quits at once, and the virtual terminal,
/// brightness and volume keys work. Everything else does nothing, Space too:
/// it is typed too often to be on its way to the app when the picker opens.
fn share_action(key: Key, mods: Mods) -> Option<Action> {
    let forward = |forward: bool| Some(Action::SharePickMove { forward });
    match key {
        Key::Backspace if mods.ctrl && mods.alt => Some(Action::Quit),
        Key::SwitchVt(vt) => Some(Action::SwitchVt(vt)),
        Key::Command(command) => Some(Action::Run(command)),
        _ if mods.ctrl || mods.alt || mods.logo => None,
        Key::Return => Some(Action::SharePickConfirm),
        Key::Escape => Some(Action::SharePickCancel),
        Key::Tab => forward(!mods.shift),
        Key::Arrow(Direction::Right) => forward(true),
        Key::Arrow(Direction::Left) => forward(false),
        Key::Arrow(Direction::Down) => Some(Action::SharePickRow { down: true }),
        Key::Arrow(Direction::Up) => Some(Action::SharePickRow { down: false }),
        _ => None,
    }
}

/// The only bindings that work while the screen is locked. Switching to a
/// text console is safe, since it has its own login, and lets the user
/// recover from a broken lock screen. The brightness and volume keys only
/// run their outside commands. Everything else, including
/// Ctrl+Alt+Backspace and Print (screen captures are refused while locked),
/// would get around the lock and goes to the lock screen instead.
fn locked_action(key: Key) -> Option<Action> {
    match key {
        Key::SwitchVt(vt) => Some(Action::SwitchVt(vt)),
        Key::Command(command) => Some(Action::Run(command)),
        _ => None,
    }
}

/// The only bindings that work while the focused window inhibits
/// shortcuts: the ways out, so a misbehaving client cannot trap the user.
/// `Super+Escape` gives rustwm its shortcuts back; Super+l locks the screen,
/// so a virtual machine cannot keep the user from locking it;
/// Ctrl+Alt+Backspace, the virtual terminal keys and the brightness, volume
/// and mic mute keys work as ever. Print goes to the window, for the
/// desktop inside it.
fn inhibited_action(key: Key, mods: Mods) -> Option<Action> {
    let super_only = mods.logo && !(mods.alt || mods.ctrl || mods.shift);
    match key {
        _ if is_super_escape(key, mods) => Some(Action::ToggleShortcutsInhibit),
        Key::Char('l') if super_only => Some(Action::Spawn(App::Lock)),
        Key::Backspace if mods.ctrl && mods.alt && !mods.logo && !mods.shift => Some(Action::Quit),
        Key::SwitchVt(vt) => Some(Action::SwitchVt(vt)),
        Key::Command(command) => Some(Action::Run(command)),
        _ => None,
    }
}

/// Super+Escape, which turns the focused window's shortcuts inhibitor off
/// and on.
fn is_super_escape(key: Key, mods: Mods) -> bool {
    key == Key::Escape && mods.logo && !(mods.alt || mods.ctrl || mods.shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desktop(number: u8) -> Desktop {
        Desktop::from_number(number).unwrap()
    }

    const SUPER: u32 = 133;
    const ALT: u32 = 64;
    const TAB: u32 = 23;
    const LEFT: u32 = 113;
    const RIGHT: u32 = 114;
    const UP: u32 = 111;
    const DOWN: u32 = 116;
    const A: u32 = 38;
    const L: u32 = 46;
    const F: u32 = 41;
    const B: u32 = 56;
    const Q: u32 = 24;
    const S: u32 = 39;
    const THREE: u32 = 12;
    const G: u32 = 42;
    const H: u32 = 43;
    const N: u32 = 57;
    const P: u32 = 33;
    const RETURN: u32 = 36;
    const SPACE: u32 = 65;
    const BACKSPACE: u32 = 22;
    const F2: u32 = 68;
    const F4: u32 = 70;
    const ESCAPE: u32 = 9;
    const DELETE: u32 = 119;
    const HOME: u32 = 110;
    const END: u32 = 115;
    const W: u32 = 25;
    const U: u32 = 30;

    fn ctrl() -> Mods {
        Mods {
            ctrl: true,
            ..Mods::default()
        }
    }

    fn logo() -> Mods {
        Mods {
            logo: true,
            ..Mods::default()
        }
    }

    fn alt() -> Mods {
        Mods {
            alt: true,
            ..Mods::default()
        }
    }

    fn shift() -> Mods {
        Mods {
            shift: true,
            ..Mods::default()
        }
    }

    fn none() -> Mods {
        Mods::default()
    }

    #[test]
    fn super_tap_launches_on_release() {
        let mut b = Bindings::default();
        assert_eq!(
            b.key(SUPER, Key::Super, true, logo()),
            Outcome::forward(None)
        );
        assert_eq!(
            b.key(SUPER, Key::Super, false, none()),
            Outcome::forward(Some(Action::ToggleOverview))
        );
    }

    fn tap_super(b: &mut Bindings, time: u32) -> Option<Action> {
        b.time = time;
        b.key(SUPER, Key::Super, true, logo());
        b.key(SUPER, Key::Super, false, none()).action
    }

    #[test]
    fn a_quick_second_super_tap_zooms_out_and_a_third_closes() {
        // The clock wraps around between the taps.
        let start = u32::MAX - 100;
        let mut b = Bindings::default();
        assert_eq!(tap_super(&mut b, start), Some(Action::ToggleOverview));
        b.overview = true;
        assert_eq!(
            tap_super(&mut b, start.wrapping_add(DOUBLE_TAP)),
            Some(Action::ZoomOverview)
        );
        b.overview_desktops = true;
        assert_eq!(
            tap_super(&mut b, start.wrapping_add(DOUBLE_TAP + 100)),
            Some(Action::ToggleOverview)
        );
    }

    #[test]
    fn a_later_second_super_tap_closes_the_overview() {
        let mut b = Bindings::default();
        tap_super(&mut b, 1000);
        b.overview = true;
        assert_eq!(
            tap_super(&mut b, 1001 + DOUBLE_TAP),
            Some(Action::ToggleOverview)
        );
        // That tap closed it, so the next one opens it, however soon.
        b.overview = false;
        assert_eq!(
            tap_super(&mut b, 1101 + DOUBLE_TAP),
            Some(Action::ToggleOverview)
        );
    }

    #[test]
    fn a_key_or_a_click_between_two_super_taps_keeps_them_apart() {
        let between: [fn(&mut Bindings); 3] = [
            |b| {
                b.key(A, Key::Char('a'), true, none());
            },
            |b| {
                b.swallow(A);
            },
            Bindings::pointer_button,
        ];
        for interrupt in between {
            let mut b = Bindings::default();
            tap_super(&mut b, 1000);
            b.overview = true;
            interrupt(&mut b);
            assert_eq!(tap_super(&mut b, 1100), Some(Action::ToggleOverview));
        }
    }

    #[test]
    fn digits_pick_a_desktop_only_while_zoomed_out() {
        let mut b = Bindings {
            overview: true,
            overview_desktops: true,
            ..Bindings::default()
        };
        let mut press = |key, mods| b.key(THREE, key, true, mods).action;
        assert_eq!(
            press(Key::Digit(3), none()),
            Some(Action::SwitchDesktop(desktop(3)))
        );
        assert_eq!(press(Key::Digit(0), none()), Some(Action::OverviewType));
        assert_eq!(press(Key::Digit(3), shift()), Some(Action::OverviewType));
        assert_eq!(press(Key::Char('a'), none()), Some(Action::OverviewType));
        assert_eq!(press(Key::Escape, none()), Some(Action::CloseOverview));
        b.overview_desktops = false;
        assert_eq!(
            b.key(THREE, Key::Digit(3), true, none()).action,
            Some(Action::OverviewType)
        );
    }

    #[test]
    fn super_shortcuts_work_in_the_overview() {
        let mut b = Bindings {
            overview: true,
            ..Bindings::default()
        };
        let shift_logo = Mods {
            shift: true,
            logo: true,
            ..none()
        };
        b.key(SUPER, Key::Super, true, logo());
        let cases = [
            (RETURN, Key::Return, logo(), Action::Spawn(App::Terminal)),
            (L, Key::Char('l'), logo(), Action::Spawn(App::Lock)),
            (Q, Key::Char('q'), logo(), Action::Close),
            (H, Key::Char('h'), logo(), Action::Minimize),
            (P, Key::Char('p'), logo(), Action::TogglePin),
            (G, Key::Char('g'), logo(), Action::Group),
            (G, Key::Char('g'), shift_logo, Action::Ungroup),
            (N, Key::Char('n'), logo(), Action::ToggleNightLight),
            (
                THREE,
                Key::Digit(3),
                logo(),
                Action::SwitchDesktop(desktop(3)),
            ),
            (
                THREE,
                Key::Digit(3),
                shift_logo,
                Action::MoveToDesktop(desktop(3)),
            ),
            (
                LEFT,
                Key::Arrow(Direction::Left),
                shift_logo,
                Action::MoveToOutput { right: false },
            ),
            (
                LEFT,
                Key::Arrow(Direction::Left),
                logo(),
                Action::Snap {
                    direction: Direction::Left,
                    first_in_hold: true,
                },
            ),
            (
                UP,
                Key::Arrow(Direction::Up),
                logo(),
                Action::Snap {
                    direction: Direction::Up,
                    first_in_hold: false,
                },
            ),
        ];
        for (keycode, key, mods, action) in cases {
            assert_eq!(
                b.key(keycode, key, true, mods),
                Outcome::intercept(Some(action)),
                "{key:?}"
            );
            assert_eq!(
                b.key(keycode, key, false, mods),
                Outcome::intercept(None),
                "{key:?}"
            );
        }
        // Super was used for shortcuts, so releasing it is not a tap.
        assert_eq!(
            b.key(SUPER, Key::Super, false, none()),
            Outcome::forward(None)
        );
    }

    #[test]
    fn overview_takes_every_key() {
        let mut b = Bindings {
            overview: true,
            ..Bindings::default()
        };
        let cases = [
            (A, Key::Char('a'), none(), Some(Action::OverviewType)),
            (THREE, Key::Digit(3), none(), Some(Action::OverviewType)),
            (
                A,
                Key::Other,
                Mods {
                    shift: true,
                    ..none()
                },
                Some(Action::OverviewType),
            ),
            (
                BACKSPACE,
                Key::Backspace,
                none(),
                Some(Action::OverviewEdit(Edit::Backspace)),
            ),
            (
                BACKSPACE,
                Key::Backspace,
                ctrl(),
                Some(Action::OverviewEdit(Edit::DeleteWordBack)),
            ),
            (
                DELETE,
                Key::Delete,
                none(),
                Some(Action::OverviewEdit(Edit::Delete)),
            ),
            (
                DELETE,
                Key::Delete,
                ctrl(),
                Some(Action::OverviewEdit(Edit::DeleteWordForward)),
            ),
            (
                HOME,
                Key::Home,
                none(),
                Some(Action::OverviewEdit(Edit::Home)),
            ),
            (END, Key::End, none(), Some(Action::OverviewEdit(Edit::End))),
            (
                W,
                Key::Char('w'),
                ctrl(),
                Some(Action::OverviewEdit(Edit::DeleteWordBack)),
            ),
            (
                U,
                Key::Char('u'),
                ctrl(),
                Some(Action::OverviewEdit(Edit::Clear)),
            ),
            (
                LEFT,
                Key::Arrow(Direction::Left),
                ctrl(),
                Some(Action::OverviewEdit(Edit::WordLeft)),
            ),
            (RETURN, Key::Return, none(), Some(Action::OverviewActivate)),
            (ESCAPE, Key::Escape, none(), Some(Action::CloseOverview)),
            (
                LEFT,
                Key::Arrow(Direction::Left),
                none(),
                Some(Action::OverviewMove(Direction::Left)),
            ),
            (
                TAB,
                Key::Tab,
                none(),
                Some(Action::OverviewMove(Direction::Right)),
            ),
            (
                TAB,
                Key::Tab,
                Mods {
                    shift: true,
                    ..none()
                },
                Some(Action::OverviewMove(Direction::Left)),
            ),
            // Other shortcuts do nothing, but their keys still do not reach a window.
            (TAB, Key::Tab, alt(), None),
            (TAB, Key::Tab, logo(), None),
            (
                L,
                Key::Char('l'),
                Mods {
                    ctrl: true,
                    ..none()
                },
                None,
            ),
            (F4, Key::F4, alt(), None),
            // The keys that work everywhere.
            (BACKSPACE, Key::Backspace, ctrl_alt(), Some(Action::Quit)),
            (F2, Key::SwitchVt(2), ctrl_alt(), Some(Action::SwitchVt(2))),
            (
                MUTE,
                Key::Command(Command::VolumeMute),
                none(),
                Some(Action::Run(Command::VolumeMute)),
            ),
        ];
        for (keycode, key, mods, action) in cases {
            assert_eq!(
                b.key(keycode, key, true, mods),
                Outcome::intercept(action),
                "{key:?}"
            );
            assert_eq!(
                b.key(keycode, key, false, mods),
                Outcome::intercept(None),
                "{key:?}"
            );
        }
        // With text in the field, Left and Right move the caret and Escape clears.
        b.overview_text = true;
        assert_eq!(
            b.key(LEFT, Key::Arrow(Direction::Left), true, none())
                .action,
            Some(Action::OverviewEdit(Edit::Left))
        );
        b.key(LEFT, Key::Arrow(Direction::Left), false, none());
        assert_eq!(
            b.key(ESCAPE, Key::Escape, true, none()).action,
            Some(Action::OverviewEdit(Edit::Clear))
        );
        b.key(ESCAPE, Key::Escape, false, none());
        assert_eq!(
            b.key(UP, Key::Arrow(Direction::Up), true, none()).action,
            Some(Action::OverviewMove(Direction::Up))
        );
        b.key(UP, Key::Arrow(Direction::Up), false, none());
        b.overview_text = false;
        // A Super tap closes the overview.
        b.key(SUPER, Key::Super, true, logo());
        assert_eq!(
            b.key(SUPER, Key::Super, false, none()).action,
            Some(Action::ToggleOverview)
        );
        // Super with another key is neither a tap nor typing.
        b.key(SUPER, Key::Super, true, logo());
        assert_eq!(
            b.key(A, Key::Char('a'), true, logo()),
            Outcome::intercept(None)
        );
        b.key(A, Key::Char('a'), false, logo());
        assert_eq!(b.key(SUPER, Key::Super, false, none()).action, None);
    }

    #[test]
    fn a_menu_over_the_overview_gets_the_keys() {
        let mut b = Bindings {
            overview: true,
            overview_menu: true,
            ..Bindings::default()
        };
        let forwarded = [
            (UP, Key::Arrow(Direction::Up), none()),
            (LEFT, Key::Arrow(Direction::Left), none()),
            (RETURN, Key::Return, none()),
            (ESCAPE, Key::Escape, none()),
            (TAB, Key::Tab, none()),
            (A, Key::Char('a'), none()),
            (Q, Key::Char('q'), logo()),
        ];
        for (keycode, key, mods) in forwarded {
            assert_eq!(
                b.key(keycode, key, true, mods),
                Outcome::forward(None),
                "{key:?}"
            );
            assert_eq!(
                b.key(keycode, key, false, mods),
                Outcome::forward(None),
                "{key:?}"
            );
        }
        let everywhere = [
            (BACKSPACE, Key::Backspace, ctrl_alt(), Action::Quit),
            (F2, Key::SwitchVt(2), ctrl_alt(), Action::SwitchVt(2)),
            (
                VOLUME_UP,
                Key::Command(Command::VolumeUp),
                none(),
                Action::Run(Command::VolumeUp),
            ),
        ];
        for (keycode, key, mods, action) in everywhere {
            assert_eq!(
                b.key(keycode, key, true, mods),
                Outcome::intercept(Some(action)),
                "{key:?}"
            );
            assert_eq!(
                b.key(keycode, key, false, mods),
                Outcome::intercept(None),
                "{key:?}"
            );
        }
        b.key(SUPER, Key::Super, true, logo());
        assert_eq!(
            b.key(SUPER, Key::Super, false, none()).action,
            Some(Action::ToggleOverview)
        );
    }

    #[test]
    fn the_overview_gets_the_keys_back_when_its_menu_closes() {
        let mut b = Bindings {
            overview: true,
            overview_menu: true,
            ..Bindings::default()
        };
        // Escape closes the menu while it is held; its release does nothing
        // to the overview.
        b.key(ESCAPE, Key::Escape, true, none());
        b.overview_menu = false;
        assert_eq!(b.key(ESCAPE, Key::Escape, false, none()).action, None);
        assert_eq!(
            b.key(ESCAPE, Key::Escape, true, none()),
            Outcome::intercept(Some(Action::CloseOverview))
        );
    }

    #[test]
    fn super_with_arrow_snaps_and_does_not_launch() {
        let mut b = Bindings::default();
        b.key(SUPER, Key::Super, true, logo());
        let left = Key::Arrow(Direction::Left);
        assert_eq!(
            b.key(LEFT, left, true, logo()),
            Outcome::intercept(Some(Action::Snap {
                direction: Direction::Left,
                first_in_hold: true
            }))
        );
        // The arrow's release is consumed as well.
        assert_eq!(b.key(LEFT, left, false, logo()), Outcome::intercept(None));
        assert_eq!(
            b.key(SUPER, Key::Super, false, none()),
            Outcome::forward(None)
        );
    }

    #[test]
    fn second_arrow_in_same_hold_combines() {
        let mut b = Bindings::default();
        b.key(SUPER, Key::Super, true, logo());
        b.key(LEFT, Key::Arrow(Direction::Left), true, logo());
        assert_eq!(
            b.key(UP, Key::Arrow(Direction::Up), true, logo()).action,
            Some(Action::Snap {
                direction: Direction::Up,
                first_in_hold: false
            })
        );

        // A new hold starts over.
        b.key(SUPER, Key::Super, false, none());
        b.key(SUPER, Key::Super, true, logo());
        assert_eq!(
            b.key(UP, Key::Arrow(Direction::Up), true, logo()).action,
            Some(Action::Snap {
                direction: Direction::Up,
                first_in_hold: true
            })
        );
    }

    #[test]
    fn super_with_other_key_does_not_launch() {
        let mut b = Bindings::default();
        b.key(SUPER, Key::Super, true, logo());
        assert_eq!(b.key(A, Key::Other, true, logo()), Outcome::forward(None));
        b.key(A, Key::Other, false, logo());
        assert_eq!(b.key(SUPER, Key::Super, false, none()).action, None);
    }

    #[test]
    fn super_with_pointer_click_does_not_launch() {
        let mut b = Bindings::default();
        b.key(SUPER, Key::Super, true, logo());
        b.pointer_button();
        assert_eq!(b.key(SUPER, Key::Super, false, none()).action, None);
    }

    #[test]
    fn super_after_other_modifier_does_not_launch() {
        let mut b = Bindings::default();
        let ctrl_logo = Mods {
            ctrl: true,
            logo: true,
            ..Mods::default()
        };
        b.key(SUPER, Key::Super, true, ctrl_logo);
        assert_eq!(b.key(SUPER, Key::Super, false, none()).action, None);
    }

    const NEXT: Option<Action> = Some(Action::Switch { forward: true });
    const PREV: Option<Action> = Some(Action::Switch { forward: false });

    #[test]
    fn alt_tab_switches_and_alt_release_finishes() {
        let mut b = Bindings::default();
        b.key(ALT, Key::Alt, true, alt());
        assert_eq!(b.key(TAB, Key::Tab, true, alt()), Outcome::intercept(NEXT));
        assert_eq!(b.key(TAB, Key::Tab, false, alt()), Outcome::intercept(None));
        assert_eq!(b.key(TAB, Key::Tab, true, alt()).action, NEXT);
        assert_eq!(
            b.key(ALT, Key::Alt, false, none()),
            Outcome::forward(Some(Action::FinishSwitch))
        );
    }

    #[test]
    fn shift_tab_and_arrows_move_the_highlight() {
        let mut b = Bindings::default();
        let alt_shift = Mods {
            alt: true,
            shift: true,
            ..Mods::default()
        };
        assert_eq!(b.key(TAB, Key::Tab, true, alt_shift).action, PREV);

        // Arrows and Escape only mean something while switching.
        let up = Key::Arrow(Direction::Up);
        assert_eq!(b.key(UP, up, true, alt()), Outcome::forward(None));
        assert_eq!(
            b.key(ESCAPE, Key::Escape, true, alt()),
            Outcome::forward(None)
        );

        b.switching = true;
        assert_eq!(
            b.key(UP, up, true, alt()),
            Outcome::intercept(Some(Action::SwitchRow { down: false }))
        );
        let left = Key::Arrow(Direction::Left);
        assert_eq!(b.key(LEFT, left, true, alt()).action, PREV);
        let right = Key::Arrow(Direction::Right);
        assert_eq!(b.key(LEFT, right, true, alt()).action, NEXT);
        assert_eq!(
            b.key(ESCAPE, Key::Escape, true, alt()),
            Outcome::intercept(Some(Action::CancelSwitch))
        );
        assert_eq!(
            b.key(ESCAPE, Key::Escape, false, alt()),
            Outcome::intercept(None)
        );
    }

    #[test]
    fn ctrl_alt_backspace_quits() {
        let mut b = Bindings::default();
        let ctrl_alt = Mods {
            ctrl: true,
            alt: true,
            ..Mods::default()
        };
        assert_eq!(
            b.key(BACKSPACE, Key::Backspace, true, ctrl_alt),
            Outcome::intercept(Some(Action::Quit))
        );
        assert_eq!(
            b.key(BACKSPACE, Key::Backspace, true, none()),
            Outcome::forward(None)
        );
    }

    #[test]
    fn vt_keysym_switches_vt() {
        let mut b = Bindings::default();
        let ctrl_alt = Mods {
            ctrl: true,
            alt: true,
            ..Mods::default()
        };
        assert_eq!(
            b.key(F2, Key::SwitchVt(2), true, ctrl_alt),
            Outcome::intercept(Some(Action::SwitchVt(2)))
        );
        assert_eq!(
            b.key(F2, Key::SwitchVt(2), false, ctrl_alt),
            Outcome::intercept(None)
        );
    }

    const VOLUME_UP: u32 = 123;
    const PRINT: u32 = 107;
    const MUTE: u32 = 121;

    #[test]
    fn command_keys_run_with_any_modifiers() {
        let mut b = Bindings::default();
        let up = Key::Command(Command::VolumeUp);
        let run = Outcome::intercept(Some(Action::Run(Command::VolumeUp)));
        assert_eq!(b.key(VOLUME_UP, up, true, none()), run);
        assert_eq!(
            b.key(VOLUME_UP, up, false, none()),
            Outcome::intercept(None)
        );
        let everything = Mods {
            logo: true,
            alt: true,
            ctrl: true,
            shift: true,
        };
        assert_eq!(b.key(VOLUME_UP, up, true, everything), run);
    }

    #[test]
    fn command_key_does_not_end_a_switch_or_launch() {
        let mut b = Bindings::default();
        let mute = Key::Command(Command::VolumeMute);
        b.key(ALT, Key::Alt, true, alt());
        b.key(TAB, Key::Tab, true, alt());
        b.switching = true;
        assert_eq!(
            b.key(MUTE, mute, true, alt()).action,
            Some(Action::Run(Command::VolumeMute))
        );
        b.key(MUTE, mute, false, alt());
        assert_eq!(b.key(TAB, Key::Tab, true, alt()).action, NEXT);
        assert_eq!(
            b.key(ALT, Key::Alt, false, none()).action,
            Some(Action::FinishSwitch)
        );

        // Super held while changing the volume is a modifier, not a tap.
        b.key(SUPER, Key::Super, true, logo());
        b.key(MUTE, mute, true, logo());
        b.key(MUTE, mute, false, logo());
        assert_eq!(b.key(SUPER, Key::Super, false, none()).action, None);
    }

    #[test]
    fn held_keys_repeat_in_the_overview_but_not_the_ones_that_close_it() {
        assert!(Action::OverviewMove(Direction::Down).repeats());
        assert!(Action::OverviewEdit(Edit::Backspace).repeats());
        assert!(Action::OverviewType.repeats());
        assert!(Action::Run(Command::VolumeUp).repeats());
        assert!(!Action::Run(Command::VolumeMute).repeats());
        assert!(!Action::ToggleOverview.repeats());
        assert!(!Action::CloseOverview.repeats());
        assert!(!Action::OverviewActivate.repeats());
    }

    #[test]
    fn only_up_and_down_commands_repeat() {
        assert!(Command::BrightnessUp.repeats());
        assert!(Command::BrightnessDown.repeats());
        assert!(Command::VolumeUp.repeats());
        assert!(Command::VolumeDown.repeats());
        assert!(!Command::VolumeMute.repeats());
        assert!(!Command::MicMute.repeats());
    }

    #[test]
    fn plain_keys_are_forwarded() {
        let mut b = Bindings::default();
        assert_eq!(b.key(TAB, Key::Tab, true, none()), Outcome::forward(None));
        assert_eq!(
            b.key(LEFT, Key::Arrow(Direction::Left), true, none()),
            Outcome::forward(None)
        );
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };
        assert_eq!(b.key(TAB, Key::Tab, true, ctrl), Outcome::forward(None));
    }

    fn ctrl_alt() -> Mods {
        Mods {
            ctrl: true,
            alt: true,
            ..Mods::default()
        }
    }

    #[test]
    fn super_shortcuts() {
        let mut b = Bindings::default();
        let cases = [
            (RETURN, Key::Return, Action::Spawn(App::Terminal)),
            (F, Key::Char('f'), Action::Spawn(App::FileManager)),
            (B, Key::Char('b'), Action::Spawn(App::Browser)),
            (Q, Key::Char('q'), Action::Close),
            (H, Key::Char('h'), Action::Minimize),
            (P, Key::Char('p'), Action::TogglePin),
            (THREE, Key::Digit(3), Action::SwitchDesktop(desktop(3))),
            (G, Key::Char('g'), Action::Group),
            (N, Key::Char('n'), Action::ToggleNightLight),
        ];
        let super_shift = Mods {
            shift: true,
            ..logo()
        };
        assert_eq!(
            b.key(P, Key::Char('p'), true, super_shift),
            Outcome::forward(None)
        );
        for (keycode, key, action) in cases {
            assert_eq!(
                b.key(keycode, key, true, logo()),
                Outcome::intercept(Some(action))
            );
            assert_eq!(b.key(keycode, key, false, logo()), Outcome::intercept(None));
            // Without Super they are typing.
            assert_eq!(b.key(keycode, key, true, none()), Outcome::forward(None));
        }
    }

    #[test]
    fn super_shift_g_ungroups() {
        let mut b = Bindings::default();
        let super_shift = Mods {
            shift: true,
            ..logo()
        };
        assert_eq!(
            b.key(G, Key::Char('g'), true, super_shift),
            Outcome::intercept(Some(Action::Ungroup))
        );
        assert_eq!(
            b.key(G, Key::Char('g'), false, super_shift),
            Outcome::intercept(None)
        );
    }

    #[test]
    fn super_digits_switch_and_super_shift_digits_move() {
        let mut b = Bindings::default();
        let super_shift = Mods {
            shift: true,
            ..logo()
        };
        assert_eq!(
            b.key(THREE, Key::Digit(3), true, logo()),
            Outcome::intercept(Some(Action::SwitchDesktop(desktop(3))))
        );
        b.key(THREE, Key::Digit(3), false, logo());
        assert_eq!(
            b.key(THREE, Key::Digit(3), true, super_shift),
            Outcome::intercept(Some(Action::MoveToDesktop(desktop(3))))
        );
        assert_eq!(
            b.key(THREE, Key::Digit(3), false, super_shift),
            Outcome::intercept(None)
        );
        let shift = Mods {
            shift: true,
            ..none()
        };
        assert_eq!(
            b.key(THREE, Key::Digit(3), true, shift),
            Outcome::forward(None)
        );
    }

    const LEFT_KEY: Key = Key::Arrow(Direction::Left);
    const RIGHT_KEY: Key = Key::Arrow(Direction::Right);
    const CTRL: u32 = 37;

    fn ctrl_super() -> Mods {
        Mods {
            ctrl: true,
            ..logo()
        }
    }

    fn on_desktop(number: u8) -> Bindings {
        Bindings {
            desktop: desktop(number),
            ..Bindings::default()
        }
    }

    #[test]
    fn ctrl_super_arrows_show_the_desktop_next_to_this_one() {
        let overview = || Bindings {
            overview: true,
            ..on_desktop(4)
        };
        let overview_with_text = || Bindings {
            overview_text: true,
            ..overview()
        };
        let all_desktops = || Bindings {
            overview_desktops: true,
            ..overview()
        };
        for mut b in [
            on_desktop(4),
            overview(),
            overview_with_text(),
            all_desktops(),
        ] {
            for (keycode, key, number) in [(LEFT, LEFT_KEY, 3), (RIGHT, RIGHT_KEY, 5)] {
                assert_eq!(
                    b.key(keycode, key, true, ctrl_super()),
                    Outcome::intercept(Some(Action::SwitchDesktop(desktop(number)))),
                    "{b:?}"
                );
                assert_eq!(
                    b.key(keycode, key, false, ctrl_super()),
                    Outcome::intercept(None)
                );
            }
        }
        assert!(!Action::SwitchDesktop(desktop(3)).repeats());
    }

    #[test]
    fn ctrl_super_arrows_stop_at_the_first_and_the_last_desktop() {
        for (number, keycode, key) in [(1, LEFT, LEFT_KEY), (9, RIGHT, RIGHT_KEY)] {
            for overview in [false, true] {
                let mut b = Bindings {
                    overview,
                    ..on_desktop(number)
                };
                assert_eq!(
                    b.key(keycode, key, true, ctrl_super()),
                    Outcome::intercept(Some(Action::ShowDesktopIndicator))
                );
                assert_eq!(
                    b.key(keycode, key, false, ctrl_super()),
                    Outcome::intercept(None)
                );
            }
        }
        assert!(!Action::ShowDesktopIndicator.repeats());
    }

    #[test]
    fn ctrl_arrows_without_super_move_by_a_word_in_the_overview() {
        let mut b = Bindings {
            overview: true,
            overview_text: true,
            ..on_desktop(4)
        };
        for (keycode, key, edit) in [
            (LEFT, LEFT_KEY, Edit::WordLeft),
            (RIGHT, RIGHT_KEY, Edit::WordRight),
        ] {
            assert_eq!(
                b.key(keycode, key, true, ctrl()).action,
                Some(Action::OverviewEdit(edit))
            );
        }
    }

    #[test]
    fn ctrl_super_arrows_do_nothing_where_super_digits_do_nothing() {
        let locked = Bindings {
            locked: true,
            ..on_desktop(4)
        };
        let inhibited = Bindings {
            inhibited: true,
            ..on_desktop(4)
        };
        let menu = Bindings {
            overview: true,
            overview_menu: true,
            ..on_desktop(4)
        };
        let dialog = Bindings {
            dialog: true,
            ..on_desktop(4)
        };
        let screenshot = Bindings {
            screenshot: true,
            ..on_desktop(4)
        };
        let share = Bindings {
            share: true,
            ..on_desktop(4)
        };
        for mut b in [locked, inhibited, menu, dialog, screenshot, share] {
            let digit = b.key(THREE, Key::Digit(3), true, logo());
            assert_eq!(digit.action, None);
            for (keycode, key) in [(LEFT, LEFT_KEY), (RIGHT, RIGHT_KEY)] {
                assert_eq!(b.key(keycode, key, true, ctrl_super()), digit, "{b:?}");
            }
        }
    }

    #[test]
    fn ctrl_super_arrows_with_another_modifier_change_no_desktop() {
        let with_shift = Mods {
            shift: true,
            ..ctrl_super()
        };
        let with_alt = Mods {
            alt: true,
            ..ctrl_super()
        };
        for mods in [with_shift, with_alt] {
            for (keycode, key) in [(LEFT, LEFT_KEY), (RIGHT, RIGHT_KEY)] {
                let mut b = on_desktop(4);
                assert_eq!(b.key(keycode, key, true, mods), Outcome::forward(None));
                b.overview = true;
                assert_eq!(b.key(keycode, key, true, mods), Outcome::intercept(None));
            }
        }
    }

    #[test]
    fn ctrl_pressed_and_released_during_a_super_hold_keeps_snapping() {
        let mut b = on_desktop(4);
        let snap = |direction, first_in_hold| {
            Outcome::intercept(Some(Action::Snap {
                direction,
                first_in_hold,
            }))
        };
        b.key(SUPER, Key::Super, true, logo());
        assert_eq!(
            b.key(LEFT, LEFT_KEY, true, logo()),
            snap(Direction::Left, true)
        );
        // Ctrl goes down while the snapping arrow is held.
        b.key(CTRL, Key::Other, true, ctrl_super());
        assert_eq!(
            b.key(LEFT, LEFT_KEY, false, ctrl_super()),
            Outcome::intercept(None)
        );
        assert_eq!(
            b.key(RIGHT, RIGHT_KEY, true, ctrl_super()).action,
            Some(Action::SwitchDesktop(desktop(5)))
        );
        // Ctrl goes up while the desktop arrow is held.
        b.key(CTRL, Key::Other, false, logo());
        assert_eq!(
            b.key(RIGHT, RIGHT_KEY, false, logo()),
            Outcome::intercept(None)
        );
        assert_eq!(
            b.key(UP, Key::Arrow(Direction::Up), true, logo()),
            snap(Direction::Up, false)
        );
        assert_eq!(
            b.key(SUPER, Key::Super, false, none()),
            Outcome::forward(None)
        );
    }

    #[test]
    fn releasing_super_after_changing_desktop_is_not_a_tap() {
        // At desktop 9, where Right does nothing, as well.
        for number in [4, 9] {
            let mut b = on_desktop(number);
            b.key(SUPER, Key::Super, true, logo());
            b.key(CTRL, Key::Other, true, ctrl_super());
            b.key(RIGHT, RIGHT_KEY, true, ctrl_super());
            b.key(RIGHT, RIGHT_KEY, false, ctrl_super());
            b.key(CTRL, Key::Other, false, logo());
            assert_eq!(b.key(SUPER, Key::Super, false, none()).action, None);
        }
    }

    #[test]
    fn super_tab_cycles_only_in_a_group() {
        let mut b = Bindings::default();
        b.key(SUPER, Key::Super, true, logo());
        assert_eq!(b.key(TAB, Key::Tab, true, logo()), Outcome::forward(None));
        b.key(TAB, Key::Tab, false, logo());
        b.grouped = true;
        assert_eq!(
            b.key(TAB, Key::Tab, true, logo()),
            Outcome::intercept(Some(Action::CycleGroup { forward: true }))
        );
        assert_eq!(
            b.key(TAB, Key::Tab, false, logo()),
            Outcome::intercept(None)
        );
        let super_shift = Mods {
            shift: true,
            ..logo()
        };
        assert_eq!(
            b.key(TAB, Key::Tab, true, super_shift).action,
            Some(Action::CycleGroup { forward: false })
        );
        b.key(TAB, Key::Tab, false, super_shift);
        // Super was used as a modifier, so releasing it does not launch.
        assert_eq!(b.key(SUPER, Key::Super, false, none()).action, None);
        // Alt+Tab still switches.
        assert_eq!(
            b.key(TAB, Key::Tab, true, alt()).action,
            Some(Action::Switch { forward: true })
        );
    }

    #[test]
    fn alt_f4_closes() {
        let mut b = Bindings::default();
        assert_eq!(
            b.key(F4, Key::F4, true, alt()),
            Outcome::intercept(Some(Action::Close))
        );
        assert_eq!(b.key(F4, Key::F4, false, alt()), Outcome::intercept(None));
        assert_eq!(b.key(F4, Key::F4, true, none()), Outcome::forward(None));
    }

    #[test]
    fn super_l_locks() {
        let mut b = Bindings::default();
        b.key(SUPER, Key::Super, true, logo());
        let l = Key::Char('l');
        assert_eq!(
            b.key(L, l, true, logo()),
            Outcome::intercept(Some(Action::Spawn(App::Lock)))
        );
        assert_eq!(b.key(L, l, false, logo()), Outcome::intercept(None));
        // Super was used as a modifier, so releasing it does not launch.
        assert_eq!(
            b.key(SUPER, Key::Super, false, none()),
            Outcome::forward(None)
        );
        // A plain l, or with other modifiers, is typing.
        assert_eq!(b.key(L, l, true, none()), Outcome::forward(None));
        let super_shift = Mods {
            shift: true,
            ..logo()
        };
        assert_eq!(b.key(L, l, true, super_shift), Outcome::forward(None));
    }

    #[test]
    fn locked_forwards_window_management_keys() {
        let mut b = Bindings {
            locked: true,
            grouped: true,
            ..Bindings::default()
        };
        let left = Key::Arrow(Direction::Left);
        let presses = [
            (SUPER, Key::Super, logo()),
            (LEFT, left, logo()),
            (TAB, Key::Tab, alt()),
            (ESCAPE, Key::Escape, alt()),
            (BACKSPACE, Key::Backspace, ctrl_alt()),
            (A, Key::Other, none()),
            (L, Key::Char('l'), logo()),
            (Q, Key::Char('q'), logo()),
            (H, Key::Char('h'), logo()),
            (G, Key::Char('g'), logo()),
            (N, Key::Char('n'), logo()),
            (TAB, Key::Tab, logo()),
            (THREE, Key::Digit(3), logo()),
        ];
        for (keycode, key, mods) in presses {
            assert_eq!(b.key(keycode, key, true, mods), Outcome::forward(None));
            assert_eq!(b.key(keycode, key, false, mods), Outcome::forward(None));
        }
        // Not even while a switch seemed to be in progress.
        b.switching = true;
        assert_eq!(b.key(LEFT, left, true, alt()), Outcome::forward(None));
        assert_eq!(b.key(ALT, Key::Alt, false, none()), Outcome::forward(None));
    }

    #[test]
    fn inhibited_forwards_shortcuts_to_the_window() {
        let mut b = Bindings {
            inhibited: true,
            grouped: true,
            ..Bindings::default()
        };
        let left = Key::Arrow(Direction::Left);
        let presses = [
            (LEFT, left, logo()),
            (TAB, Key::Tab, alt()),
            (F4, Key::F4, alt()),
            (Q, Key::Char('q'), logo()),
            (H, Key::Char('h'), logo()),
            (G, Key::Char('g'), logo()),
            (N, Key::Char('n'), logo()),
            (TAB, Key::Tab, logo()),
            (THREE, Key::Digit(3), logo()),
            (RETURN, Key::Return, logo()),
        ];
        for (keycode, key, mods) in presses {
            assert_eq!(b.key(keycode, key, true, mods), Outcome::forward(None));
            assert_eq!(b.key(keycode, key, false, mods), Outcome::forward(None));
        }
        // A Super tap reaches the window and leaves the overview closed.
        assert_eq!(
            b.key(SUPER, Key::Super, true, none()),
            Outcome::forward(None)
        );
        assert_eq!(
            b.key(SUPER, Key::Super, false, none()),
            Outcome::forward(None)
        );
    }

    #[test]
    fn inhibited_keeps_the_ways_out() {
        let mut b = Bindings {
            inhibited: true,
            ..Bindings::default()
        };
        assert_eq!(
            b.key(ESCAPE, Key::Escape, true, logo()),
            Outcome::intercept(Some(Action::ToggleShortcutsInhibit))
        );
        assert_eq!(
            b.key(ESCAPE, Key::Escape, false, logo()),
            Outcome::intercept(None)
        );
        assert_eq!(
            b.key(ESCAPE, Key::Escape, true, none()),
            Outcome::forward(None)
        );
        assert_eq!(
            b.key(BACKSPACE, Key::Backspace, true, ctrl_alt()),
            Outcome::intercept(Some(Action::Quit))
        );
        assert_eq!(
            b.key(F2, Key::SwitchVt(2), true, ctrl_alt()),
            Outcome::intercept(Some(Action::SwitchVt(2)))
        );
        assert_eq!(
            b.key(F4, Key::Command(Command::VolumeUp), true, none()),
            Outcome::intercept(Some(Action::Run(Command::VolumeUp)))
        );
    }

    #[test]
    fn inhibited_still_locks_the_screen() {
        let mut b = Bindings {
            inhibited: true,
            ..Bindings::default()
        };
        assert_eq!(
            b.key(L, Key::Char('l'), true, logo()),
            Outcome::intercept(Some(Action::Spawn(App::Lock)))
        );
        assert_eq!(
            b.key(L, Key::Char('l'), false, logo()),
            Outcome::intercept(None)
        );
        assert_eq!(
            b.key(
                L,
                Key::Char('l'),
                true,
                Mods {
                    shift: true,
                    ..logo()
                }
            ),
            Outcome::forward(None)
        );
    }

    #[test]
    fn super_escape_turns_the_inhibitor_back_on() {
        let mut b = Bindings {
            has_inhibitor: true,
            ..Bindings::default()
        };
        assert_eq!(
            b.key(ESCAPE, Key::Escape, true, logo()),
            Outcome::intercept(Some(Action::ToggleShortcutsInhibit))
        );
    }

    #[test]
    fn super_escape_reaches_a_window_without_an_inhibitor() {
        let mut b = Bindings::default();
        assert_eq!(
            b.key(ESCAPE, Key::Escape, true, logo()),
            Outcome::forward(None)
        );
    }

    #[test]
    fn print_reaches_an_inhibiting_window() {
        let mut b = Bindings {
            inhibited: true,
            ..Bindings::default()
        };
        assert_eq!(b.key(F4, Key::Print, true, none()), Outcome::forward(None));
    }

    #[test]
    fn super_released_in_an_inhibiting_window_does_not_open_the_overview() {
        let mut b = Bindings::default();
        assert_eq!(
            b.key(SUPER, Key::Super, true, logo()),
            Outcome::forward(None)
        );
        // The focus moved to a window that inhibits shortcuts.
        b.inhibited = true;
        assert_eq!(
            b.key(SUPER, Key::Super, false, none()),
            Outcome::forward(None)
        );
    }

    #[test]
    fn locked_allows_vt_switch_and_command_keys() {
        let mut b = Bindings {
            locked: true,
            ..Bindings::default()
        };
        assert_eq!(
            b.key(F2, Key::SwitchVt(2), true, ctrl_alt()),
            Outcome::intercept(Some(Action::SwitchVt(2)))
        );
        assert_eq!(
            b.key(F2, Key::SwitchVt(2), false, ctrl_alt()),
            Outcome::intercept(None)
        );
        let up = Key::Command(Command::VolumeUp);
        assert_eq!(
            b.key(VOLUME_UP, up, true, none()),
            Outcome::intercept(Some(Action::Run(Command::VolumeUp)))
        );
        assert_eq!(
            b.key(VOLUME_UP, up, false, none()),
            Outcome::intercept(None)
        );
        // Captures are refused while locked, so Print goes to the lock
        // screen rather than taking a screenshot.
        for mods in [none(), shift(), alt()] {
            assert_eq!(
                b.key(PRINT, Key::Print, true, mods),
                Outcome::forward(None),
                "{mods:?}"
            );
        }
    }

    #[test]
    fn print_opens_the_overlay_or_takes_a_screenshot() {
        let cases = [
            (none(), Some(Action::ScreenshotOverlay { area: false })),
            (shift(), Some(Action::Screenshot(Shot::Screen))),
            (alt(), Some(Action::Screenshot(Shot::Window))),
            (ctrl_alt(), None),
            (logo(), None),
        ];
        let desktop = Bindings::default;
        let overview = || Bindings {
            overview: true,
            ..Bindings::default()
        };
        let menu = || Bindings {
            overview: true,
            overview_menu: true,
            ..Bindings::default()
        };
        let dialog = || Bindings {
            dialog: true,
            ..Bindings::default()
        };
        for mut b in [desktop(), overview(), menu(), dialog()] {
            for (mods, action) in cases {
                let outcome = b.key(PRINT, Key::Print, true, mods);
                assert_eq!(outcome.action, action, "{mods:?} {b:?}");
                assert!(action.is_none() || !outcome.forward, "{mods:?} {b:?}");
                b.key(PRINT, Key::Print, false, mods);
            }
        }
        // With other modifiers it is the window's.
        assert!(desktop().key(PRINT, Key::Print, true, logo()).forward);
        assert!(!Action::Screenshot(Shot::Screen).repeats());
        assert!(!Action::ScreenshotOverlay { area: false }.repeats());
    }

    #[test]
    fn super_shift_s_selects_an_area() {
        let super_shift = Mods {
            shift: true,
            ..logo()
        };
        for overview in [false, true] {
            let mut b = Bindings {
                overview,
                ..Bindings::default()
            };
            assert_eq!(
                b.key(S, Key::Char('s'), true, super_shift),
                Outcome::intercept(Some(Action::ScreenshotOverlay { area: true }))
            );
            b.key(S, Key::Char('s'), false, super_shift);
            assert_eq!(b.key(S, Key::Char('s'), true, logo()).action, None);
        }
    }

    fn screenshot() -> Bindings {
        Bindings {
            screenshot: true,
            ..Bindings::default()
        }
    }

    #[test]
    fn the_screenshot_overlay_takes_every_key() {
        let mut b = Bindings {
            inhibited: true,
            ..screenshot()
        };
        let cases = [
            (RETURN, Key::Return, none(), Some(Action::ScreenshotConfirm)),
            (SPACE, Key::Space, none(), Some(Action::ScreenshotConfirm)),
            (ESCAPE, Key::Escape, none(), Some(Action::ScreenshotCancel)),
            (A, Key::Char('a'), none(), None),
            (RETURN, Key::Return, logo(), None),
            (Q, Key::Char('q'), logo(), None),
            (TAB, Key::Tab, alt(), None),
            (PRINT, Key::Print, none(), None),
            (BACKSPACE, Key::Backspace, ctrl_alt(), Some(Action::Quit)),
            (F2, Key::SwitchVt(2), ctrl_alt(), Some(Action::SwitchVt(2))),
            (
                VOLUME_UP,
                Key::Command(Command::VolumeUp),
                none(),
                Some(Action::Run(Command::VolumeUp)),
            ),
        ];
        for (keycode, key, mods, action) in cases {
            assert_eq!(
                b.key(keycode, key, true, mods),
                Outcome::intercept(action),
                "{key:?} {mods:?}"
            );
            assert_eq!(b.key(keycode, key, false, mods), Outcome::intercept(None));
        }
    }

    #[test]
    fn the_arrow_keys_move_the_screenshot_area() {
        let mut b = screenshot();
        for (mods, far) in [(none(), false), (shift(), true)] {
            let action = Action::ScreenshotMove {
                direction: Direction::Left,
                far,
            };
            assert_eq!(
                b.key(LEFT, Key::Arrow(Direction::Left), true, mods),
                Outcome::intercept(Some(action))
            );
            // Holding the key glides the area; it is not repeated.
            assert!(!action.repeats());
            b.key(LEFT, Key::Arrow(Direction::Left), false, mods);
        }
        for mods in [ctrl(), alt(), logo()] {
            assert_eq!(
                b.key(LEFT, Key::Arrow(Direction::Left), true, mods),
                Outcome::intercept(None)
            );
            b.key(LEFT, Key::Arrow(Direction::Left), false, mods);
        }
    }

    #[test]
    fn super_tap_in_the_screenshot_overlay_does_not_open_the_overview() {
        let mut b = screenshot();
        b.key(SUPER, Key::Super, true, logo());
        assert_eq!(
            b.key(SUPER, Key::Super, false, none()),
            Outcome::intercept(None)
        );
    }

    #[test]
    fn the_lock_and_the_dialog_come_before_the_screenshot_overlay() {
        let mut b = Bindings {
            locked: true,
            ..screenshot()
        };
        assert_eq!(
            b.key(RETURN, Key::Return, true, none()),
            Outcome::forward(None)
        );
        let mut b = Bindings {
            dialog: true,
            ..screenshot()
        };
        assert_eq!(
            b.key(RETURN, Key::Return, true, none()).action,
            Some(Action::DialogPress)
        );
    }

    fn share() -> Bindings {
        Bindings {
            share: true,
            ..Bindings::default()
        }
    }

    #[test]
    fn the_share_picker_takes_every_key() {
        let mut b = Bindings {
            inhibited: true,
            ..share()
        };
        let forward = |forward| Some(Action::SharePickMove { forward });
        let row = |down| Some(Action::SharePickRow { down });
        let cases = [
            (RETURN, Key::Return, none(), Some(Action::SharePickConfirm)),
            (SPACE, Key::Space, none(), None),
            (ESCAPE, Key::Escape, none(), Some(Action::SharePickCancel)),
            (TAB, Key::Tab, none(), forward(true)),
            (TAB, Key::Tab, shift(), forward(false)),
            (RIGHT, RIGHT_KEY, none(), forward(true)),
            (LEFT, LEFT_KEY, none(), forward(false)),
            (DOWN, Key::Arrow(Direction::Down), none(), row(true)),
            (UP, Key::Arrow(Direction::Up), none(), row(false)),
            (A, Key::Char('a'), none(), None),
            (RETURN, Key::Return, logo(), None),
            (ESCAPE, Key::Escape, logo(), None),
            (Q, Key::Char('q'), logo(), None),
            (L, Key::Char('l'), logo(), None),
            (TAB, Key::Tab, alt(), None),
            (PRINT, Key::Print, none(), None),
            (BACKSPACE, Key::Backspace, ctrl_alt(), Some(Action::Quit)),
            (F2, Key::SwitchVt(2), ctrl_alt(), Some(Action::SwitchVt(2))),
            (
                VOLUME_UP,
                Key::Command(Command::VolumeUp),
                none(),
                Some(Action::Run(Command::VolumeUp)),
            ),
        ];
        for (keycode, key, mods, action) in cases {
            assert_eq!(
                b.key(keycode, key, true, mods),
                Outcome::intercept(action),
                "{key:?} {mods:?}"
            );
            assert_eq!(b.key(keycode, key, false, mods), Outcome::intercept(None));
        }
    }

    #[test]
    fn super_tap_in_the_share_picker_does_not_open_the_overview() {
        let mut b = share();
        b.key(SUPER, Key::Super, true, logo());
        assert_eq!(
            b.key(SUPER, Key::Super, false, none()),
            Outcome::intercept(None)
        );
    }

    #[test]
    fn super_held_while_the_share_picker_opens_and_is_used_is_no_tap() {
        let mut b = Bindings::default();
        b.key(SUPER, Key::Super, true, logo());
        b.share = true;
        b.key(A, Key::Char('a'), true, logo());
        b.share = false;
        assert_eq!(b.key(SUPER, Key::Super, false, none()).action, None);
    }

    #[test]
    fn the_lock_and_the_dialog_come_before_the_share_picker() {
        let mut b = Bindings {
            locked: true,
            ..share()
        };
        assert_eq!(
            b.key(RETURN, Key::Return, true, none()),
            Outcome::forward(None)
        );
        let mut b = Bindings {
            dialog: true,
            ..share()
        };
        assert_eq!(
            b.key(RETURN, Key::Return, true, none()).action,
            Some(Action::DialogPress)
        );
    }

    #[test]
    fn space_types_in_the_overview_and_the_window() {
        let mut b = Bindings {
            overview: true,
            ..Bindings::default()
        };
        assert_eq!(
            b.key(SPACE, Key::Space, true, none()),
            Outcome::intercept(Some(Action::OverviewType))
        );
        let mut b = Bindings::default();
        assert_eq!(
            b.key(SPACE, Key::Space, true, none()),
            Outcome::forward(None)
        );
    }

    #[test]
    fn only_command_keys_run_an_outside_command() {
        let volume = Key::Command(Command::VolumeUp);
        assert_eq!(volume.outside_command(), Some(Command::VolumeUp));
        assert_eq!(Key::Print.outside_command(), None);
        assert_eq!(Key::Return.outside_command(), None);
    }

    #[test]
    fn super_held_across_lock_does_not_launch() {
        let mut b = Bindings::default();
        b.key(SUPER, Key::Super, true, logo());
        b.locked = true;
        assert_eq!(
            b.key(SUPER, Key::Super, false, none()),
            Outcome::forward(None)
        );
        // Nor does a tap that started while locked, released after unlock.
        b.key(SUPER, Key::Super, true, logo());
        b.locked = false;
        assert_eq!(b.key(SUPER, Key::Super, false, none()).action, None);
    }

    #[test]
    fn key_pressed_before_lock_has_its_release_consumed() {
        let mut b = Bindings::default();
        let left = Key::Arrow(Direction::Left);
        b.key(SUPER, Key::Super, true, logo());
        assert!(b.key(LEFT, left, true, logo()).action.is_some());
        b.locked = true;
        assert_eq!(b.key(LEFT, left, false, logo()), Outcome::intercept(None));
    }

    #[test]
    fn dialog_takes_every_key() {
        let mut b = Bindings {
            dialog: true,
            ..Bindings::default()
        };
        let shift = Mods {
            shift: true,
            ..none()
        };
        let right = Key::Arrow(Direction::Right);
        let left = Key::Arrow(Direction::Left);
        let cases = [
            (RETURN, Key::Return, none(), Some(Action::DialogPress)),
            (ESCAPE, Key::Escape, none(), Some(Action::DialogCancel)),
            (
                TAB,
                Key::Tab,
                none(),
                Some(Action::DialogMove { forward: true }),
            ),
            (
                TAB,
                Key::Tab,
                shift,
                Some(Action::DialogMove { forward: false }),
            ),
            (
                RIGHT,
                right,
                none(),
                Some(Action::DialogMove { forward: true }),
            ),
            (
                LEFT,
                left,
                none(),
                Some(Action::DialogMove { forward: false }),
            ),
            (
                UP,
                Key::Arrow(Direction::Up),
                none(),
                Some(Action::DialogMove { forward: false }),
            ),
            // Typing, Super shortcuts and other combinations do nothing.
            (A, Key::Char('a'), none(), None),
            (RETURN, Key::Return, logo(), None),
            (Q, Key::Char('q'), logo(), None),
            (H, Key::Char('h'), logo(), None),
            (F4, Key::F4, alt(), None),
        ];
        for (keycode, key, mods, action) in cases {
            assert_eq!(
                b.key(keycode, key, true, mods),
                Outcome::intercept(action),
                "{key:?} {mods:?}"
            );
            // Releases of consumed presses never reach a window either.
            assert_eq!(b.key(keycode, key, false, mods), Outcome::intercept(None));
        }
    }

    #[test]
    fn dialog_keeps_the_keys_that_work_everywhere() {
        let mut b = Bindings {
            dialog: true,
            ..Bindings::default()
        };
        let ctrl_alt = Mods {
            ctrl: true,
            alt: true,
            ..none()
        };
        assert_eq!(
            b.key(BACKSPACE, Key::Backspace, true, ctrl_alt).action,
            Some(Action::Quit)
        );
        assert_eq!(
            b.key(F2, Key::SwitchVt(2), true, ctrl_alt).action,
            Some(Action::SwitchVt(2))
        );
        assert_eq!(
            b.key(VOLUME_UP, Key::Command(Command::VolumeUp), true, none())
                .action,
            Some(Action::Run(Command::VolumeUp))
        );
    }

    #[test]
    fn super_tap_in_the_dialog_does_not_open_the_overview() {
        let mut b = Bindings {
            dialog: true,
            ..Bindings::default()
        };
        assert_eq!(
            b.key(SUPER, Key::Super, true, logo()),
            Outcome::intercept(None)
        );
        assert_eq!(
            b.key(SUPER, Key::Super, false, none()),
            Outcome::intercept(None)
        );
    }

    #[test]
    fn a_swallowed_press_takes_its_release_along() {
        let mut b = Bindings::default();
        assert_eq!(b.swallow(RETURN), Outcome::intercept(None));
        assert_eq!(
            b.key(RETURN, Key::Return, false, none()),
            Outcome::intercept(None)
        );
        // A swallowed Super is no tap.
        b.key(SUPER, Key::Super, true, logo());
        b.swallow(A);
        assert_eq!(b.key(SUPER, Key::Super, false, none()).action, None);
    }

    #[test]
    fn lock_beats_the_dialog() {
        let mut b = Bindings {
            dialog: true,
            locked: true,
            ..Bindings::default()
        };
        // The lock screen gets the key, not the dialog.
        assert_eq!(
            b.key(RETURN, Key::Return, true, none()),
            Outcome::forward(None)
        );
    }
}
