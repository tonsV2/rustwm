//! Where screenshots are saved and what their files are called.

use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io::{self, Write},
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::Context;
use chrono::NaiveDateTime;
use tracing::warn;

/// The directory for screenshots, given `screenshot.directory` from the
/// config. Blocks while `xdg-user-dir` runs.
pub fn directory(configured: Option<&str>) -> anyhow::Result<PathBuf> {
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")?;
    Ok(match configured {
        Some(directory) if !directory.is_empty() => expand_home(directory, &home),
        _ => default_directory(
            env_pictures(env::var_os("XDG_PICTURES_DIR")).or_else(xdg_pictures),
            &home,
        ),
    })
}

/// Replaces `~` or `$HOME` at the start of `directory`. A relative path is
/// taken from the home directory.
fn expand_home(directory: &str, home: &Path) -> PathBuf {
    for prefix in ["~", "$HOME"] {
        match directory.strip_prefix(prefix) {
            Some("") => return home.to_path_buf(),
            Some(rest) if rest.starts_with('/') => return home.join(rest.trim_start_matches('/')),
            _ => {}
        }
    }
    home.join(directory)
}

/// `xdg-user-dir` answers with the home directory when no pictures directory
/// is set; `~/Pictures` is a better place then.
fn default_directory(pictures: Option<PathBuf>, home: &Path) -> PathBuf {
    pictures
        .filter(|pictures| pictures.is_absolute() && pictures != home)
        .unwrap_or_else(|| home.join("Pictures"))
        .join("Screenshots")
}

/// `XDG_PICTURES_DIR` from the environment wins over `user-dirs.dirs`, as
/// the XDG spec has it; not every `xdg-user-dir` honours it.
fn env_pictures(value: Option<OsString>) -> Option<PathBuf> {
    value.filter(|dir| !dir.is_empty()).map(PathBuf::from)
}

fn xdg_pictures() -> Option<PathBuf> {
    let output = Command::new("xdg-user-dir")
        .arg("PICTURES")
        .stdin(Stdio::null())
        .output()
        .inspect_err(|err| warn!(%err, "failed to run xdg-user-dir; using ~/Pictures"))
        .ok()?;
    let mut path = output.stdout;
    if path.last() == Some(&b'\n') {
        path.pop();
    }
    Some(PathBuf::from(OsString::from_vec(path)))
}

/// Writes `png` to a new file in `directory`, which is created if missing.
pub fn write_new(directory: &Path, taken: NaiveDateTime, png: &[u8]) -> anyhow::Result<PathBuf> {
    fs::create_dir_all(directory)
        .with_context(|| format!("cannot create {}", directory.display()))?;
    let (path, mut file) = create_new(directory, taken)
        .with_context(|| format!("cannot create a file in {}", directory.display()))?;
    if let Err(err) = file.write_all(png) {
        // Half a picture is of no use, such as when the disk is full.
        let _ = fs::remove_file(&path);
        return Err(err).with_context(|| format!("cannot write {}", path.display()));
    }
    Ok(path)
}

/// Creates the first file name for `taken` that is free.
fn create_new(directory: &Path, taken: NaiveDateTime) -> io::Result<(PathBuf, File)> {
    let mut attempt = 0;
    loop {
        let path = directory.join(file_name(taken, attempt));
        match File::create_new(&path) {
            Ok(file) => return Ok((path, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => attempt += 1,
            Err(err) => return Err(err),
        }
    }
}

/// Named as GNOME does, with `-1`, `-2` and so on for later attempts.
fn file_name(taken: NaiveDateTime, attempt: u32) -> String {
    let time = taken.format("%Y-%m-%d %H-%M-%S");
    match attempt {
        0 => format!("Screenshot From {time}.png"),
        n => format!("Screenshot From {time}-{n}.png"),
    }
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;

    use super::*;

    fn taken() -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 3, 9)
            .and_then(|date| date.and_hms_opt(7, 5, 2))
            .unwrap()
    }

    #[test]
    fn file_names() {
        assert_eq!(
            file_name(taken(), 0),
            "Screenshot From 2026-03-09 07-05-02.png"
        );
        assert_eq!(
            file_name(taken(), 2),
            "Screenshot From 2026-03-09 07-05-02-2.png"
        );
    }

    #[test]
    fn home_is_expanded() {
        let home = Path::new("/home/me");
        let cases = [
            ("~", "/home/me"),
            ("~/shots", "/home/me/shots"),
            ("$HOME", "/home/me"),
            ("$HOME/a b/shots", "/home/me/a b/shots"),
            ("~//shots", "/home/me/shots"),
            ("/srv/shots", "/srv/shots"),
            ("shots", "/home/me/shots"),
            // Neither is the home directory.
            ("~other/shots", "/home/me/~other/shots"),
            ("$HOMEWORK", "/home/me/$HOMEWORK"),
        ];
        for (directory, expected) in cases {
            assert_eq!(expand_home(directory, home), Path::new(expected));
        }
    }

    #[test]
    fn default_is_in_the_pictures_directory() {
        let home = Path::new("/home/me");
        let default = |pictures: Option<&str>| default_directory(pictures.map(PathBuf::from), home);
        assert_eq!(
            default(Some("/home/me/Billeder")),
            Path::new("/home/me/Billeder/Screenshots")
        );
        let fallback = Path::new("/home/me/Pictures/Screenshots");
        assert_eq!(default(None), fallback);
        assert_eq!(default(Some("")), fallback);
        assert_eq!(default(Some("/home/me")), fallback);
        assert_eq!(default(Some("/home/me/")), fallback);
    }

    #[test]
    fn pictures_variable_counts_when_set() {
        assert_eq!(
            env_pictures(Some("/tmp/scratch/Pictures".into())),
            Some(PathBuf::from("/tmp/scratch/Pictures"))
        );
        assert_eq!(env_pictures(Some("".into())), None);
        assert_eq!(env_pictures(None), None);
    }

    #[test]
    fn files_are_never_overwritten() {
        let directory = env::temp_dir().join(format!("rustwm-screenshot-{}", std::process::id()));
        let nested = directory.join("new");
        let first = write_new(&nested, taken(), b"one").unwrap();
        let second = write_new(&nested, taken(), b"two").unwrap();
        assert_eq!(first, nested.join(file_name(taken(), 0)));
        assert_eq!(second, nested.join(file_name(taken(), 1)));
        assert_eq!(fs::read(first).unwrap(), b"one");
        assert_eq!(fs::read(second).unwrap(), b"two");
        fs::remove_dir_all(directory).unwrap();
    }
}
