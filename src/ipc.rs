//! What the compositor's control socket and its clients, `rustwmctl` and
//! `rustwm-share-chooser`, agree on: where the socket is and what goes over it.
//!
//! The socket is `$XDG_RUNTIME_DIR/rustwm/<wayland socket name>.sock`, so
//! each running rustwm has its own and a client finds it from
//! `WAYLAND_DISPLAY`. A client sends one request line and gets one line
//! back, then the connection closes. The answer to `share-pick` comes once the
//! user has picked, and closing the connection before that withdraws it.

use std::{
    env,
    ffi::OsStr,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
};

use anyhow::{Context, anyhow};

pub const USAGE: &str = "usage: rustwmctl night-light toggle|status | test key <key> [press|release|tap] | test pointer <x> <y> | test button left|right|middle [press|release|click] | test scroll <dy> | test swipe <fingers> <dx> <dy> | test output add <width>x<height>[@<scale>] | test output remove <name> | test state";
/// Replies that start with this are errors.
pub const ERROR_PREFIX: &str = "error: ";

/// The requests the compositor understands, one per line.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// Turn the night light off or on until morning, as Super+n does.
    NightLightToggle,
    /// What the night light is doing, as JSON for Waybar.
    NightLightStatus,
    /// Scripted input and state for tests, on the headless backend only.
    Test(TestRequest),
    /// Only for `rustwm-share-chooser`: it waits for as long as the user
    /// takes, which `rustwmctl` does not.
    SharePick(ShareKinds),
}

/// What an app asked to share. At least one is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShareKinds {
    pub monitors: bool,
    pub windows: bool,
}

/// The answer to [`Request::SharePick`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharePicked {
    /// The output with this name.
    Monitor(String),
    /// The window with this ext-foreign-toplevel-list identifier.
    Window(String),
    /// The user declined.
    Nothing,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TestRequest {
    /// `code` is an evdev key code.
    Key { code: u32, action: Press },
    /// An absolute position in logical coordinates.
    Pointer { x: f64, y: f64 },
    /// `button` is an evdev button code.
    Button { button: u32, action: Press },
    /// Vertical wheel scroll in logical pixels, 15 to a notch.
    Scroll { dy: f64 },
    /// A whole touchpad swipe, in libinput's unaccelerated units.
    Swipe { fingers: u32, dx: f64, dy: f64 },
    /// Connects a monitor.
    OutputAdd(OutputSpec),
    /// Disconnects the monitor with this name.
    OutputRemove { name: String },
    /// The compositor's state as one line of JSON.
    State,
}

/// A headless output's size in pixels and its scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutputSpec {
    pub width: i32,
    pub height: i32,
    pub scale: f64,
}

/// Pressing a key or button, letting go, or both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    Press,
    Release,
    Tap,
}

impl Request {
    /// Parses one request line; the error says what is wrong with it.
    pub fn parse(text: &str) -> Result<Request, String> {
        let words: Vec<&str> = text.split_whitespace().collect();
        match words.as_slice() {
            ["night-light", "toggle"] => Ok(Request::NightLightToggle),
            ["night-light", "status"] => Ok(Request::NightLightStatus),
            ["test", rest @ ..] => parse_test(rest).map(Request::Test),
            ["share-pick", kinds @ ..] => parse_share_kinds(kinds).map(Request::SharePick),
            _ => Err(format!("unknown command {text:?}")),
        }
    }
}

impl ShareKinds {
    /// The request line that asks for these.
    pub fn request(self) -> String {
        let mut line = "share-pick".to_string();
        if self.monitors {
            line.push_str(" monitors");
        }
        if self.windows {
            line.push_str(" windows");
        }
        line
    }
}

fn parse_share_kinds(words: &[&str]) -> Result<ShareKinds, String> {
    let (monitors, windows) = match words {
        ["monitors"] => (true, false),
        ["windows"] => (false, true),
        ["monitors", "windows"] | ["windows", "monitors"] => (true, true),
        _ => {
            return Err(format!(
                "expected monitors, windows or both, not {:?}",
                words.join(" ")
            ));
        }
    };
    Ok(ShareKinds { monitors, windows })
}

impl SharePicked {
    pub fn to_line(&self) -> String {
        match self {
            SharePicked::Monitor(name) => format!("monitor {name}"),
            SharePicked::Window(identifier) => format!("window {identifier}"),
            SharePicked::Nothing => "none".to_string(),
        }
    }

    pub fn parse(line: &str) -> Option<SharePicked> {
        match line.split_once(' ') {
            Some(("monitor", name)) => Some(SharePicked::Monitor(name.to_string())),
            Some(("window", identifier)) => Some(SharePicked::Window(identifier.to_string())),
            None if line == "none" => Some(SharePicked::Nothing),
            _ => None,
        }
    }
}

const MONITOR_CHOICE: &str = "Monitor: ";
const WINDOW_CHOICE: &str = "Window: ";

/// What the app asked to share, from the choices xdg-desktop-portal-wlr gives
/// a dmenu chooser: it only lists that kind. `None` when there is no choice.
pub fn share_kinds(choices: &[&str]) -> Option<ShareKinds> {
    let any = |kind| choices.iter().any(|choice| choice.starts_with(kind));
    let kinds = ShareKinds {
        monitors: any(MONITOR_CHOICE),
        windows: any(WINDOW_CHOICE),
    };
    (kinds.monitors || kinds.windows).then_some(kinds)
}

/// The portal's own line for `picked`, which it compares byte for byte:
/// `Monitor: <name> <description>`, in older versions without the description,
/// or `Window: <title> (<identifier>)`. A title can hold anything, another
/// window's identifier too, so only the end of the line counts.
pub fn chosen_line<'a>(choices: &[&'a str], picked: &SharePicked) -> Option<&'a str> {
    let is_picked = |choice: &str| match picked {
        SharePicked::Monitor(name) => choice
            .strip_prefix(MONITOR_CHOICE)
            .and_then(|rest| rest.strip_prefix(name.as_str()))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' ')),
        SharePicked::Window(identifier) => {
            choice.starts_with(WINDOW_CHOICE) && choice.ends_with(&format!(" ({identifier})"))
        }
        SharePicked::Nothing => false,
    };
    choices.iter().copied().find(|choice| is_picked(choice))
}

impl OutputSpec {
    /// Parses `WIDTHxHEIGHT[@SCALE]`.
    pub fn parse(text: &str) -> Result<OutputSpec, String> {
        let (size, scale) = text.split_once('@').unwrap_or((text, "1"));
        let (width, height) = size
            .split_once('x')
            .ok_or_else(|| format!("{text:?} is not WIDTHxHEIGHT[@SCALE]"))?;
        let spec = OutputSpec {
            width: width
                .parse()
                .map_err(|err| format!("bad width in {text:?}: {err}"))?,
            height: height
                .parse()
                .map_err(|err| format!("bad height in {text:?}: {err}"))?,
            scale: parse_number(scale)?,
        };
        if spec.width <= 0 || spec.height <= 0 {
            return Err(format!("{text:?} has no area"));
        }
        if spec.scale <= 0.0 {
            return Err(format!("scale in {text:?} must be positive"));
        }
        Ok(spec)
    }
}

fn parse_test(words: &[&str]) -> Result<TestRequest, String> {
    match words {
        ["key", key, action @ ..] => Ok(TestRequest::Key {
            code: key_code(key).ok_or_else(|| format!("unknown key {key:?}"))?,
            action: parse_press(action, "tap")?,
        }),
        ["pointer", x, y] => Ok(TestRequest::Pointer {
            x: parse_number(x)?,
            y: parse_number(y)?,
        }),
        ["button", button, action @ ..] => Ok(TestRequest::Button {
            button: button_code(button).ok_or_else(|| format!("unknown button {button:?}"))?,
            action: parse_press(action, "click")?,
        }),
        ["scroll", dy] => Ok(TestRequest::Scroll {
            dy: parse_number(dy)?,
        }),
        ["swipe", fingers, dx, dy] => Ok(TestRequest::Swipe {
            fingers: fingers
                .parse()
                .map_err(|err| format!("bad finger count {fingers:?}: {err}"))?,
            dx: parse_number(dx)?,
            dy: parse_number(dy)?,
        }),
        ["output", "add", spec] => OutputSpec::parse(spec).map(TestRequest::OutputAdd),
        ["output", "remove", name] => Ok(TestRequest::OutputRemove {
            name: name.to_string(),
        }),
        ["state"] => Ok(TestRequest::State),
        _ => Err(format!("unknown test command {:?}", words.join(" "))),
    }
}

/// `press`, `release`, or `both` (`tap` for keys, `click` for buttons),
/// which is also the default.
fn parse_press(words: &[&str], both: &str) -> Result<Press, String> {
    match words {
        [] => Ok(Press::Tap),
        ["press"] => Ok(Press::Press),
        ["release"] => Ok(Press::Release),
        [word] if *word == both => Ok(Press::Tap),
        _ => Err(format!(
            "expected press, release or {both}, not {:?}",
            words.join(" ")
        )),
    }
}

fn parse_number(text: &str) -> Result<f64, String> {
    text.parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .ok_or_else(|| format!("{text:?} is not a number"))
}

/// The highest evdev key code (`KEY_MAX`).
const KEY_MAX: u32 = 0x2ff;

/// The evdev code of a key: a name from the table, or else a number. The
/// names come first, so `1` is the key 1 rather than evdev code 1 (Esc).
pub fn key_code(name: &str) -> Option<u32> {
    const LETTERS: [(char, u32); 26] = [
        ('q', 16),
        ('w', 17),
        ('e', 18),
        ('r', 19),
        ('t', 20),
        ('y', 21),
        ('u', 22),
        ('i', 23),
        ('o', 24),
        ('p', 25),
        ('a', 30),
        ('s', 31),
        ('d', 32),
        ('f', 33),
        ('g', 34),
        ('h', 35),
        ('j', 36),
        ('k', 37),
        ('l', 38),
        ('z', 44),
        ('x', 45),
        ('c', 46),
        ('v', 47),
        ('b', 48),
        ('n', 49),
        ('m', 50),
    ];
    let code = match name {
        "esc" => 1,
        "backspace" => 14,
        "tab" => 15,
        "enter" => 28,
        "ctrl" => 29,
        "shift" => 42,
        "alt" => 56,
        "space" => 57,
        "print" => 99,
        "home" => 102,
        "up" => 103,
        "left" => 105,
        "right" => 106,
        "end" => 107,
        "down" => 108,
        "delete" => 111,
        "super" => 125,
        "f11" => 87,
        "f12" => 88,
        _ => {
            return function_key(name)
                .or_else(|| single_char_key(name, &LETTERS))
                .or_else(|| name.parse().ok().filter(|&code| code <= KEY_MAX));
        }
    };
    Some(code)
}

/// F1 to F10, which are numbered in a row.
fn function_key(name: &str) -> Option<u32> {
    let n: u32 = name.strip_prefix('f')?.parse().ok()?;
    (1..=10).contains(&n).then_some(58 + n)
}

/// A letter, or a digit on the top row (1 to 9, then 0).
fn single_char_key(name: &str, letters: &[(char, u32)]) -> Option<u32> {
    let mut chars = name.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    match c {
        '0' => Some(11),
        '1'..='9' => Some(c as u32 - '1' as u32 + 2),
        _ => letters.iter().find(|(l, _)| *l == c).map(|(_, code)| *code),
    }
}

/// The evdev code of a mouse button.
pub fn button_code(name: &str) -> Option<u32> {
    match name {
        "left" => Some(0x110),
        "right" => Some(0x111),
        "middle" => Some(0x112),
        _ => None,
    }
}

/// The control socket of the rustwm whose Wayland socket is `display`,
/// under `runtime_dir` (`XDG_RUNTIME_DIR`). `None` when `display` names no
/// socket.
pub fn socket_path(runtime_dir: &OsStr, display: &str) -> Option<PathBuf> {
    // WAYLAND_DISPLAY may be a full path to the socket.
    let name = Path::new(display).file_name()?;
    let mut file = name.to_os_string();
    file.push(".sock");
    Some(Path::new(runtime_dir).join("rustwm").join(file))
}

/// Connects to the control socket of the rustwm this program runs in.
pub fn connect() -> anyhow::Result<UnixStream> {
    let display = env::var("WAYLAND_DISPLAY")
        .context("WAYLAND_DISPLAY is not set; run this inside rustwm")?;
    let runtime_dir = env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
    let path = socket_path(&runtime_dir, &display)
        .ok_or_else(|| anyhow!("WAYLAND_DISPLAY {display:?} names no socket"))?;
    UnixStream::connect(&path).with_context(|| {
        format!(
            "failed to connect to {}; is rustwm running?",
            path.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_requests() {
        for (monitors, windows) in [(true, true), (true, false), (false, true)] {
            let kinds = ShareKinds { monitors, windows };
            assert_eq!(
                Request::parse(&kinds.request()),
                Ok(Request::SharePick(kinds))
            );
        }
        for text in [
            "share-pick",
            "share-pick monitors monitors",
            "share-pick monitors windows windows",
            "share-pick screens",
        ] {
            assert!(Request::parse(text).is_err(), "{text:?} was accepted");
        }
    }

    #[test]
    fn share_answers() {
        for picked in [
            SharePicked::Monitor("DP-1".into()),
            SharePicked::Window("abc123".into()),
            SharePicked::Nothing,
        ] {
            assert_eq!(SharePicked::parse(&picked.to_line()), Some(picked));
        }
        for line in ["", "none of them", "monitor", "error: no"] {
            assert_eq!(SharePicked::parse(line), None, "{line:?}");
        }
    }

    #[test]
    fn share_kinds_follow_the_choices() {
        let kinds = |monitors, windows| Some(ShareKinds { monitors, windows });
        assert_eq!(
            share_kinds(&["Monitor: DP-1 Dell", "Window: a (1)"]),
            kinds(true, true)
        );
        assert_eq!(share_kinds(&["Monitor: DP-1"]), kinds(true, false));
        assert_eq!(
            share_kinds(&["Window: Monitor: DP-1 (1)"]),
            kinds(false, true)
        );
        assert_eq!(share_kinds(&[]), None);
        assert_eq!(share_kinds(&["something else"]), None);
    }

    #[test]
    fn the_portals_line_for_a_monitor() {
        let monitor = |name: &str| SharePicked::Monitor(name.into());
        let choices = [
            "Window: Monitor: DP-1 (ab)",
            "Monitor: DP-10 Dell U2720Q",
            "Monitor: DP-1 Dell U2720Q",
        ];
        assert_eq!(chosen_line(&choices, &monitor("DP-1")), Some(choices[2]));
        assert_eq!(chosen_line(&choices, &monitor("DP-10")), Some(choices[1]));
        assert_eq!(chosen_line(&choices, &monitor("DP-2")), None);
        // xdg-desktop-portal-wlr 0.8.0 leaves the description out.
        let choices = ["Monitor: DP-10", "Monitor: DP-1"];
        assert_eq!(chosen_line(&choices, &monitor("DP-1")), Some(choices[1]));
    }

    #[test]
    fn the_portals_line_for_a_window() {
        let window = |identifier: &str| SharePicked::Window(identifier.into());
        let choices = [
            "Window: copy of (bb) (aa)",
            "Window: notes (draft) (bb)",
            "Window:  (cc)",
            "Monitor: DP-1 Dell (dd)",
        ];
        assert_eq!(chosen_line(&choices, &window("aa")), Some(choices[0]));
        assert_eq!(chosen_line(&choices, &window("bb")), Some(choices[1]));
        assert_eq!(chosen_line(&choices, &window("cc")), Some(choices[2]));
        assert_eq!(chosen_line(&choices, &window("draft")), None);
        assert_eq!(chosen_line(&choices, &window("dd")), None);
        assert_eq!(chosen_line(&choices, &window("a")), None);
        assert_eq!(chosen_line(&choices, &SharePicked::Nothing), None);
    }

    #[test]
    fn socket_path_from_the_wayland_display() {
        let runtime_dir = OsStr::new("/run/user/1000");
        let expected = PathBuf::from("/run/user/1000/rustwm/wayland-1.sock");
        assert_eq!(
            socket_path(runtime_dir, "wayland-1"),
            Some(expected.clone())
        );
        assert_eq!(
            socket_path(runtime_dir, "/run/user/1000/wayland-1"),
            Some(expected)
        );
        assert_eq!(socket_path(runtime_dir, "/"), None);
    }

    #[test]
    fn night_light_requests() {
        assert_eq!(
            Request::parse("night-light toggle"),
            Ok(Request::NightLightToggle)
        );
        assert_eq!(
            Request::parse("night-light status"),
            Ok(Request::NightLightStatus)
        );
        assert!(Request::parse("night-light").is_err());
        assert!(Request::parse("").is_err());
    }

    #[test]
    fn test_requests() {
        let test = |text| match Request::parse(text) {
            Ok(Request::Test(request)) => request,
            other => panic!("{text:?} parsed as {other:?}"),
        };
        assert_eq!(
            test("test key super"),
            TestRequest::Key {
                code: 125,
                action: Press::Tap
            }
        );
        assert_eq!(
            test("test key 30 press"),
            TestRequest::Key {
                code: 30,
                action: Press::Press
            }
        );
        assert_eq!(
            test("test key alt release"),
            TestRequest::Key {
                code: 56,
                action: Press::Release
            }
        );
        assert_eq!(
            test("test pointer 10 20.5"),
            TestRequest::Pointer { x: 10.0, y: 20.5 }
        );
        assert_eq!(
            test("test button left"),
            TestRequest::Button {
                button: 0x110,
                action: Press::Tap
            }
        );
        assert_eq!(
            test("test button right click"),
            TestRequest::Button {
                button: 0x111,
                action: Press::Tap
            }
        );
        assert_eq!(test("test scroll -15"), TestRequest::Scroll { dy: -15.0 });
        assert_eq!(
            test("test swipe 3 -150 0.5"),
            TestRequest::Swipe {
                fingers: 3,
                dx: -150.0,
                dy: 0.5
            }
        );
        assert_eq!(
            test("test output add 2560x1440@1.5"),
            TestRequest::OutputAdd(OutputSpec {
                width: 2560,
                height: 1440,
                scale: 1.5
            })
        );
        assert_eq!(
            test("test output remove HEADLESS-2"),
            TestRequest::OutputRemove {
                name: "HEADLESS-2".into()
            }
        );
        assert_eq!(test("test state"), TestRequest::State);
    }

    #[test]
    fn bad_test_requests() {
        for text in [
            "test",
            "test key",
            "test key nokey",
            "test key a click",
            "test button left tap",
            "test button back",
            "test pointer 1",
            "test pointer 1 nan",
            "test scroll",
            "test swipe 3 -150",
            "test swipe -3 -150 0",
            "test swipe 3 -150 inf",
            "test output",
            "test output add",
            "test output add 1280",
            "test output add 0x1024",
            "test output remove",
            "test state now",
        ] {
            assert!(Request::parse(text).is_err(), "{text:?} was accepted");
        }
    }

    #[test]
    fn key_names() {
        let expected = [
            ("esc", 1),
            ("1", 2),
            ("9", 10),
            ("0", 11),
            ("tab", 15),
            ("q", 16),
            ("a", 30),
            ("l", 38),
            ("z", 44),
            ("m", 50),
            ("f1", 59),
            ("f10", 68),
            ("f11", 87),
            ("f12", 88),
            ("print", 99),
            ("left", 105),
            ("super", 125),
            ("30", 30),
            ("125", 125),
        ];
        for (name, code) in expected {
            assert_eq!(key_code(name), Some(code), "{name}");
        }
        assert_eq!(key_code("767"), Some(767));
        for name in ["f0", "f13", "A", "ab", "", "-1", "768", "4294967295"] {
            assert_eq!(key_code(name), None, "{name}");
        }
    }
}
