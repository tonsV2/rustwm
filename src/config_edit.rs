//! `rustwm config`: reads and changes `config.toml` from the command line,
//! for scripts and the settings window.
//!
//! Edits go through `toml_edit`, which keeps the comments, order and
//! formatting of everything it does not touch, and the result is checked with
//! the compositor's own [`Config::parse`] before it is written. The file is
//! replaced by renaming a new file over it, which the reload watcher sees
//! (see [`crate::reload`]), so a change applies at once.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::Serialize;
use toml_edit::{DocumentMut, InlineTable, Item, RawString, Table, TableLike, Value};

use crate::{
    config::{Config, KeyboardConfig},
    keymap,
};

/// What `rustwm config get --json` prints.
#[derive(Debug, Serialize)]
pub struct Settings {
    /// Every setting, from the file where it is set and the default otherwise.
    pub settings: Config,
    /// The dotted keys the file sets, such as `"input.natural_scroll"`, so a
    /// caller can tell a default (for example the automatic output scale)
    /// from a value that happens to equal it.
    pub in_file: Vec<String>,
    /// What is odd about settings rustwm accepts, by dotted key.
    pub warnings: BTreeMap<&'static str, String>,
}

/// The settings in `text`, the contents of `config.toml`.
pub fn settings(text: &str) -> Result<Settings, String> {
    let settings = Config::parse(text).map_err(|err| err.to_string())?;
    let document = parse_document(text)?;
    let mut in_file = Vec::new();
    collect_keys(document.as_table(), "", &mut in_file);
    for key in &mut in_file {
        if let Some(rest) = key.strip_prefix("shortcuts.") {
            *key = format!("commands.{rest}");
        }
    }
    in_file.sort();
    let warnings = keymap::warning(&keymap::resolve(&settings.keyboard))
        .map(|warning| ("keyboard.layout", warning))
        .into_iter()
        .collect();
    Ok(Settings {
        settings,
        in_file,
        warnings,
    })
}

/// The settings as `key = value` lines, for people reading a terminal.
pub fn settings_text(settings: &Settings) -> Result<String, String> {
    let json = serde_json::to_value(&settings.settings).map_err(|err| err.to_string())?;
    let mut lines = String::new();
    if let Some(sections) = json.as_object() {
        for (section, values) in sections {
            add_lines(section, values, &settings.in_file, &mut lines);
        }
    }
    Ok(lines)
}

/// Adds the line for `key`, or for each setting under it if it is a table.
fn add_lines(key: &str, value: &serde_json::Value, in_file: &[String], lines: &mut String) {
    if let Some(table) = value.as_object() {
        for (name, value) in table {
            add_lines(&format!("{key}.{name}"), value, in_file, lines);
        }
        return;
    }
    let origin = if in_file.iter().any(|set| set == key) {
        "set"
    } else {
        "default"
    };
    if value.is_null() {
        lines.push_str(&format!("# {key} is not set\n"));
    } else {
        lines.push_str(&format!("{key} = {value}  # {origin}\n"));
    }
}

/// `text` with `key`, a dotted path such as `input.natural_scroll`, set to
/// `value`, a TOML value such as `true`, `1.25` or `"us"`.
pub fn set(text: &str, key: &str, value: &str) -> Result<String, String> {
    let path = key_path(key)?;
    let value = value.trim().parse::<Value>().map_err(|err| {
        format!(
            "{value:?} is not a TOML value; strings need quotes, like '\"us\"': {}",
            first_line(&err.to_string())
        )
    })?;
    keeping_line_endings(text, |text| {
        let mut document = parse_document(text)?;
        let path = with_section_alias(&document, path);
        set_in(document.as_table_mut(), &path, value, false)?;
        validate(text, document)
    })
}

/// `text` without `key`, so the setting goes back to its default. A table
/// left empty is removed too, unless it holds a comment, or, for a
/// `[table]`, comment lines follow its header, which describe it.
pub fn unset(text: &str, key: &str) -> Result<String, String> {
    let path = key_path(key)?;
    keeping_line_endings(text, |text| {
        let mut document = parse_document(text)?;
        let path = with_section_alias(&document, path);
        remove_in(document.as_table_mut(), &path, false)?;
        drop_bare_sections(&mut document, &path);
        validate(text, document)
    })
}

/// Removes the `[table]`s on `path` that are empty, with no comment of their
/// own and none on the lines after their header. Those lines belong, to
/// `toml_edit`, to whatever comes next, so removing the header would leave
/// them under the table before it.
fn drop_bare_sections(document: &mut DocumentMut, path: &[String]) {
    for end in (1..path.len()).rev() {
        let Some(Item::Table(table)) = item_at(document.as_table(), &path[..end]) else {
            continue;
        };
        if table.is_dotted() || table.is_implicit() || !table.is_empty() {
            continue;
        }
        let decor = table.decor();
        if raw_text(decor.prefix()).contains('#') || raw_text(decor.suffix()).contains('#') {
            continue;
        }
        let Some(position) = table.position() else {
            continue;
        };
        if comment_follows(document, position) {
            continue;
        }
        let (name, parent) = path[..end].split_last().expect("end is at least 1");
        if let Some(parent) = item_at_mut(document.as_table_mut(), parent) {
            parent.remove(name);
        }
    }
}

fn item_at<'a>(table: &'a Table, path: &[String]) -> Option<&'a Item> {
    let (name, rest) = path.split_first()?;
    let item = table.get(name)?;
    if rest.is_empty() {
        return Some(item);
    }
    item_at(item.as_table()?, rest)
}

fn item_at_mut<'a>(table: &'a mut Table, path: &[String]) -> Option<&'a mut Table> {
    match path.split_first() {
        None => Some(table),
        Some((name, rest)) => item_at_mut(table.get_mut(name)?.as_table_mut()?, rest),
    }
}

/// Whether the lines after the header of the table at `position`, up to the
/// next header or the end of the file, hold a comment.
fn comment_follows(document: &DocumentMut, position: isize) -> bool {
    let mut next: Option<(isize, bool)> = None;
    visit_headers(document.as_table(), &mut |table| {
        if let Some(at) = table.position()
            && at > position
            && next.is_none_or(|(soonest, _)| at < soonest)
        {
            next = Some((at, raw_text(table.decor().prefix()).contains('#')));
        }
    });
    match next {
        Some((_, commented)) => commented,
        None => raw_text(Some(document.trailing())).contains('#'),
    }
}

fn visit_headers(table: &Table, visit: &mut impl FnMut(&Table)) {
    for (_, item) in table.iter() {
        match item {
            Item::Table(child) => {
                visit(child);
                visit_headers(child, visit);
            }
            Item::ArrayOfTables(array) => {
                for child in array.iter() {
                    visit(child);
                    visit_headers(child, visit);
                }
            }
            _ => {}
        }
    }
}

/// Runs `edit` on `text` with `\n` line endings and gives the result the
/// file's `\r\n` back when it had them, as `toml_edit` writes new lines with
/// `\n` alone.
fn keeping_line_endings(
    text: &str,
    edit: impl FnOnce(&str) -> Result<String, String>,
) -> Result<String, String> {
    let crlf = text.find('\n').is_some_and(|i| text[..i].ends_with('\r'));
    if !crlf {
        return edit(text);
    }
    let edited = edit(&text.replace("\r\n", "\n"))?;
    Ok(edited.replace('\n', "\r\n"))
}

/// Where `config.toml` is, from `XDG_CONFIG_HOME` or `HOME`.
pub fn config_path() -> Result<PathBuf, String> {
    crate::config::path().ok_or_else(|| "neither XDG_CONFIG_HOME nor HOME is set".to_string())
}

/// The file's text, empty when it does not exist yet.
pub fn read(path: &Path) -> Result<String, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(format!("cannot read {}: {err}", path.display())),
    }
}

/// Reads the file at `path`, changes it with `edit` and writes the result
/// back if it differs. Nothing is written when `edit` fails.
///
/// Two `rustwm config` commands run at once (a settings window and a script)
/// would each read the old file and the later write would lose the earlier
/// change, so the whole read, edit and write holds a lock on the directory.
/// Editors do not take it; an editor saving at the same moment can still
/// lose the change.
pub fn edit_file(
    path: &Path,
    edit: impl FnOnce(&str) -> Result<String, String>,
) -> Result<(), String> {
    let path = real_path(path);
    let dir = path
        .parent()
        .ok_or_else(|| format!("{} has no directory", path.display()))?;
    fs::create_dir_all(dir).map_err(|err| format!("cannot create {}: {err}", dir.display()))?;
    let lock = File::open(dir).map_err(|err| format!("cannot open {}: {err}", dir.display()))?;
    lock.lock()
        .map_err(|err| format!("cannot lock {}: {err}", dir.display()))?;

    let old = read(&path)?;
    let new = edit(&old)?;
    if new == old {
        return Ok(());
    }
    write_atomically(&path, &new)
}

/// Replaces the file at `path` with `text` by writing a new file next to it
/// and renaming it over the old one, so neither rustwm nor an editor ever
/// reads a half-written file. The new file keeps the old one's permissions.
pub fn write_atomically(path: &Path, text: &str) -> Result<(), String> {
    let permissions = match fs::metadata(path) {
        Ok(metadata) => {
            if metadata.permissions().readonly() {
                return Err(format!("{} is read-only", path.display()));
            }
            Some(metadata.permissions())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(format!("cannot read {}: {err}", path.display())),
    };
    let name = path
        .file_name()
        .ok_or_else(|| format!("{} is not a file name", path.display()))?;
    let temp = path.with_file_name(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let result = write_new_file(&temp, text, permissions)
        .and_then(|()| fs::rename(&temp, path))
        .map_err(|err| format!("cannot write {}: {err}", path.display()));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn write_new_file(path: &Path, text: &str, permissions: Option<fs::Permissions>) -> io::Result<()> {
    let mut file = File::create(path)?;
    if let Some(permissions) = permissions {
        file.set_permissions(permissions)?;
    }
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

/// The file a symlinked `config.toml` points at, so writing replaces that
/// file rather than the link.
pub fn real_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn parse_document(text: &str) -> Result<DocumentMut, String> {
    text.parse::<DocumentMut>()
        .map_err(|err| format!("config.toml is not valid TOML: {err}"))
}

/// The edited file's text, if rustwm accepts it.
fn validate(old: &str, document: DocumentMut) -> Result<String, String> {
    let text = document.to_string();
    let new = Config::parse(&text).map_err(|err| err.to_string())?;
    let old = Config::parse(old).unwrap_or_default();
    if new.keyboard != old.keyboard {
        check_keymap(&old.keyboard, &new.keyboard)?;
    }
    Ok(text)
}

/// Refuses a keyboard layout that does not exist, which rustwm would only
/// log. If the old one does not exist either, any change is let through, or
/// a wrong layout and variant could not be corrected one at a time.
fn check_keymap(old: &KeyboardConfig, new: &KeyboardConfig) -> Result<(), String> {
    let names = keymap::resolve(new);
    if keymap::exists(&names) || !keymap::exists(&keymap::resolve(old)) {
        return Ok(());
    }
    Err(keymap::missing(&names))
}

fn key_path(key: &str) -> Result<Vec<String>, String> {
    let path: Vec<String> = key.split('.').map(str::to_string).collect();
    if path.iter().any(|part| part.is_empty()) {
        return Err(format!(
            "{key:?} is not a setting; settings look like input.natural_scroll"
        ));
    }
    Ok(path)
}

/// `[commands]` is still accepted as `[shortcuts]`, so a file using the old
/// name gets its keys there rather than a second, conflicting table.
fn with_section_alias(document: &DocumentMut, mut path: Vec<String>) -> Vec<String> {
    if path[0] == "commands"
        && !document.contains_key("commands")
        && document.contains_key("shortcuts")
    {
        path[0] = "shortcuts".to_string();
    }
    path
}

fn first_line(text: &str) -> &str {
    text.lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or(text)
}

/// The dotted keys of every value under `table`, whichever way the file
/// writes its tables.
fn collect_keys(table: &dyn TableLike, prefix: &str, keys: &mut Vec<String>) {
    for (name, item) in table.iter() {
        let key = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}.{name}")
        };
        match item.as_table_like() {
            Some(child) => collect_keys(child, &key, keys),
            None => keys.push(key),
        }
    }
}

/// Sets `path` under `table`, creating the tables on the way. `inline` says
/// whether `table` is an inline table, whose new children must be inline too.
/// Setting an existing table to an inline one changes the settings that lists
/// and keeps the others, so settings only valid together can be set at once.
fn set_in(
    table: &mut dyn TableLike,
    path: &[String],
    value: Value,
    inline: bool,
) -> Result<(), String> {
    let (name, rest) = path.split_first().ok_or("empty setting")?;
    if rest.is_empty() {
        if let Value::InlineTable(values) = &value
            && let Some(item) = table.get_mut(name)
        {
            let child_inline = item.is_inline_table();
            if let Some(child) = item.as_table_like_mut() {
                for (name, value) in values {
                    set_in(child, &[name.to_string()], value.clone(), child_inline)?;
                }
                return Ok(());
            }
        }
        return set_value(table, name, value, inline);
    }
    if !table.contains_key(name) {
        let child = if inline {
            Item::Value(Value::InlineTable(InlineTable::new()))
        } else {
            Item::Table(Table::new())
        };
        table.insert(name, child);
    }
    let item = table.get_mut(name).ok_or("missing table")?;
    let child_inline = item.is_inline_table();
    let child = item
        .as_table_like_mut()
        .ok_or_else(|| format!("{name} is a value, not a table"))?;
    set_in(child, rest, value, child_inline)
}

/// Replaces the value of `name` in place, keeping the spacing around it and a
/// comment after it, or adds it at the end of `table`.
fn set_value(
    table: &mut dyn TableLike,
    name: &str,
    mut value: Value,
    inline: bool,
) -> Result<(), String> {
    match table.get_mut(name) {
        Some(Item::Value(old)) => {
            *value.decor_mut() = old.decor().clone();
            *old = value;
        }
        Some(Item::None) | None => {
            value.decor_mut().clear();
            if inline {
                // The space before an inline table's `}` belongs to its last
                // value; it moves to the new last one rather than ending up
                // before the comma.
                if let Some(suffix) = take_last_suffix(table) {
                    value.decor_mut().set_suffix(suffix);
                }
            }
            table.insert(name, Item::Value(value));
        }
        Some(_) => return Err(format!("{name} is a table, not a value")),
    }
    Ok(())
}

/// Removes the spacing after the last value in `table` and returns it.
fn take_last_suffix(table: &mut dyn TableLike) -> Option<String> {
    let last = table.iter().last().map(|(key, _)| key.to_string())?;
    let value = table.get_mut(&last)?.as_value_mut()?;
    let suffix = raw_text(value.decor().suffix()).to_string();
    value.decor_mut().set_suffix("");
    Some(suffix)
}

/// Removes `path` under `table`, then any table on the way left empty and
/// without comments. A key that is not there is not an error: it already
/// has its default.
fn remove_in(table: &mut dyn TableLike, path: &[String], inline: bool) -> Result<(), String> {
    let (name, rest) = path.split_first().ok_or("empty setting")?;
    if rest.is_empty() {
        return match table.get(name) {
            None => Ok(()),
            Some(item) if item.is_value() => {
                let was_last = table.iter().last().is_some_and(|(key, _)| key == name);
                let removed = table.remove(name);
                // Hand the space before `}` on to the new last value, as
                // `set_value` takes it when adding one.
                if inline && was_last {
                    let suffix = removed
                        .as_ref()
                        .and_then(Item::as_value)
                        .map(|value| raw_text(value.decor().suffix()).to_string());
                    let last = table.iter().last().map(|(key, _)| key.to_string());
                    if let (Some(suffix), Some(last)) = (suffix, last)
                        && let Some(value) = table.get_mut(&last).and_then(Item::as_value_mut)
                    {
                        value.decor_mut().set_suffix(suffix);
                    }
                }
                Ok(())
            }
            Some(_) => Err(format!("{name} is a table, not a value")),
        };
    }
    let Some(item) = table.get_mut(name) else {
        return Ok(());
    };
    let child_inline = item.is_inline_table();
    match item {
        Item::Table(child) if rest.len() == 1 && !child.is_dotted() => {
            remove_from_table(child, &rest[0])?
        }
        _ => match item.as_table_like_mut() {
            Some(child) => remove_in(child, rest, child_inline)?,
            None => return Err(format!("{name} is a value, not a table")),
        },
    }
    if table.get(name).is_some_and(is_empty_without_comments) {
        table.remove(name);
    }
    Ok(())
}

/// Removes `name` from a `[table]`, keeping the comment lines above it where
/// they are: on the next key, or after the key or header before it. They
/// often describe the setting, as in the sample config, and stay useful for
/// setting it again.
fn remove_from_table(table: &mut Table, name: &str) -> Result<(), String> {
    let Some(index) = table.iter().position(|(key, _)| key == name) else {
        return Ok(());
    };
    if !table.get(name).is_some_and(Item::is_value) {
        return Err(format!("{name} is a table, not a value"));
    }
    let Some((key, _)) = table.remove_entry(name) else {
        return Ok(());
    };
    let Some(comment) = leading_comment(key.leaf_decor().prefix()) else {
        return Ok(());
    };
    let next = table.iter().nth(index).map(|(key, _)| key.to_string());
    let previous = index
        .checked_sub(1)
        .and_then(|i| table.iter().nth(i))
        .map(|(key, _)| key.to_string());
    if let Some(next) = next {
        if let Some(mut key) = table.key_mut(&next) {
            let decor = key.leaf_decor_mut();
            let prefix = format!("{comment}{}", raw_text(decor.prefix()));
            decor.set_prefix(prefix);
        }
    } else if let Some(previous) = previous {
        if let Some(Item::Value(value)) = table.get_mut(&previous) {
            append_lines(value.decor_mut(), &comment);
        }
    } else {
        append_lines(table.decor_mut(), &comment);
    }
    Ok(())
}

/// The comment lines in a key's prefix, up to the line the key is on, or
/// `None` when it has no comment.
fn leading_comment(prefix: Option<&RawString>) -> Option<String> {
    let text = raw_text(prefix);
    if !text.contains('#') {
        return None;
    }
    let end = text.rfind('\n').map_or(0, |i| i + 1);
    Some(text[..end].to_string())
}

/// Puts `lines` (each ending in a newline) after whatever `decor`'s suffix
/// ends its line with, so they come out on the lines below it.
fn append_lines(decor: &mut toml_edit::Decor, lines: &str) {
    let suffix = format!(
        "{}\n{}",
        raw_text(decor.suffix()),
        lines.strip_suffix('\n').unwrap_or(lines)
    );
    decor.set_suffix(suffix);
}

fn raw_text(raw: Option<&RawString>) -> &str {
    raw.and_then(RawString::as_str).unwrap_or("")
}

fn is_empty_without_comments(item: &Item) -> bool {
    let (empty, decor) = match item {
        Item::Table(table) if table.is_dotted() || table.is_implicit() => {
            (table.is_empty(), table.decor())
        }
        Item::Value(Value::InlineTable(table)) => (table.is_empty(), table.decor()),
        _ => return false,
    };
    empty && !raw_text(decor.prefix()).contains('#') && !raw_text(decor.suffix()).contains('#')
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMENTED: &str = "\
# rustwm settings.

[output]
# Without this line, rustwm guesses.
scale = 1.25

[input]
# Pointer speed.
pointer_speed = 0.0   # a little slow
natural_scroll = false
tap_to_click = true
";

    #[test]
    fn set_keeps_everything_else_byte_for_byte() {
        let text = set(COMMENTED, "input.natural_scroll", "true").unwrap();
        assert_eq!(
            text,
            COMMENTED.replace("natural_scroll = false", "natural_scroll = true")
        );
        let text = set(COMMENTED, "input.pointer_speed", "0.5").unwrap();
        assert_eq!(
            text,
            COMMENTED.replace("pointer_speed = 0.0   #", "pointer_speed = 0.5   #")
        );
    }

    #[test]
    fn sample_config_round_trips() {
        let sample = include_str!("../resources/config.toml");
        let text = set(sample, "input.natural_scroll", "true").unwrap();
        assert_eq!(
            text,
            sample.replacen("natural_scroll = false", "natural_scroll = true", 1)
        );
        let text = unset(sample, "output.scale").unwrap();
        assert_eq!(text, sample.replacen("scale = 1.25\n", "", 1));
        // Set again, the key goes right under the header: after a round
        // trip through the file the comment belongs to the next table.
        let again = set(&text, "output.scale", "1.25").unwrap();
        assert_eq!(
            again,
            text.replacen("[output]\n", "[output]\nscale = 1.25\n", 1)
        );
    }

    #[test]
    fn sample_config_keeps_a_section_whose_only_key_is_set_then_unset() {
        let sample = include_str!("../resources/config.toml");
        let set = set(sample, "screenshot.directory", "\"~/Shots\"").unwrap();
        assert_eq!(unset(&set, "screenshot.directory").unwrap(), sample);
    }

    #[test]
    fn set_and_unset_keep_crlf_line_endings() {
        let file = COMMENTED.replace('\n', "\r\n");
        let text = set(&file, "keyboard.layout", "\"us\"").unwrap();
        assert_eq!(
            text,
            format!("{COMMENTED}\n[keyboard]\nlayout = \"us\"\n").replace('\n', "\r\n")
        );
        let text = unset(&file, "input.tap_to_click").unwrap();
        assert_eq!(
            text,
            COMMENTED
                .replace("tap_to_click = true\n", "")
                .replace('\n', "\r\n")
        );
    }

    #[test]
    fn set_adds_a_key_to_its_table() {
        let text = set(COMMENTED, "input.click_method", "\"areas\"").unwrap();
        assert_eq!(
            text,
            COMMENTED.replace(
                "tap_to_click = true\n",
                "tap_to_click = true\nclick_method = \"areas\"\n"
            )
        );
    }

    #[test]
    fn set_creates_a_missing_section() {
        let text = set(COMMENTED, "keyboard.layout", "\"us\"").unwrap();
        assert_eq!(text, format!("{COMMENTED}\n[keyboard]\nlayout = \"us\"\n"));
        let text = set("", "night_light.temperature", "3000").unwrap();
        assert_eq!(text, "[night_light]\ntemperature = 3000\n");
    }

    #[test]
    fn set_edits_dotted_keys() {
        let file = "# mine\ninput.natural_scroll = false\nosd.enabled = true\n";
        let text = set(file, "input.natural_scroll", "true").unwrap();
        assert_eq!(
            text,
            "# mine\ninput.natural_scroll = true\nosd.enabled = true\n"
        );
        let text = set(file, "input.tap_to_click", "false").unwrap();
        assert_eq!(
            text,
            "# mine\ninput.natural_scroll = false\ninput.tap_to_click = false\nosd.enabled = true\n"
        );
    }

    #[test]
    fn set_edits_inline_tables() {
        let file = "input = { natural_scroll = false, tap_to_click = true } # touchpad\n";
        let text = set(file, "input.natural_scroll", "true").unwrap();
        assert_eq!(
            text,
            "input = { natural_scroll = true, tap_to_click = true } # touchpad\n"
        );
        let text = set(file, "input.pointer_speed", "0.5").unwrap();
        assert_eq!(
            text,
            "input = { natural_scroll = false, tap_to_click = true, pointer_speed = 0.5 } # touchpad\n"
        );
    }

    #[test]
    fn set_uses_the_old_section_name() {
        let text = set(
            "[shortcuts]\nmic_mute = \"\"\n",
            "commands.terminal",
            "\"foot\"",
        )
        .unwrap();
        assert_eq!(text, "[shortcuts]\nmic_mute = \"\"\nterminal = \"foot\"\n");
    }

    #[test]
    fn set_rejects_what_rustwm_would() {
        for (key, value) in [
            ("input.natural_scrolling", "true"),
            ("input.natural_scroll", "\"yes\""),
            ("input.natural_scroll", "yes"),
            ("night_light.temperature", "500"),
            ("night_light.latitude", "55.0"),
            ("input", "true"),
            ("input..natural_scroll", "true"),
            ("output.scale.x", "1"),
            ("output.scale", "nan"),
            ("input.pointer_speed", "-inf"),
            ("night_light.latitude", "inf"),
        ] {
            assert!(set(COMMENTED, key, value).is_err(), "{key} = {value}");
        }
    }

    #[test]
    fn unset_removes_the_key_and_keeps_its_comment() {
        let text = unset(COMMENTED, "input.pointer_speed").unwrap();
        assert_eq!(
            text,
            COMMENTED.replace("pointer_speed = 0.0   # a little slow\n", "")
        );
        let text = unset(COMMENTED, "input.tap_to_click").unwrap();
        assert_eq!(text, COMMENTED.replace("tap_to_click = true\n", ""));
    }

    #[test]
    fn unset_of_the_last_key_keeps_its_comment_in_place() {
        let file = "[input]\nnatural_scroll = true # mine\n# Fingers or areas.\nclick_method = \"areas\"\n\n[osd]\nenabled = false\n";
        let text = unset(file, "input.click_method").unwrap();
        assert_eq!(
            text,
            "[input]\nnatural_scroll = true # mine\n# Fingers or areas.\n\n[osd]\nenabled = false\n"
        );
        assert_eq!(
            set(&text, "input.natural_scroll", "false").unwrap(),
            text.replace("= true", "= false")
        );
    }

    #[test]
    fn unset_keeps_a_commented_table_and_drops_a_bare_one() {
        let text = unset(COMMENTED, "output.scale").unwrap();
        assert_eq!(text, COMMENTED.replace("scale = 1.25\n", ""));
        assert_eq!(unset(&text, "output.scale").unwrap(), text);

        let text = unset(
            "[osd]\nenabled = false\n\n[lock]\nfade_ms = 0\n",
            "osd.enabled",
        )
        .unwrap();
        assert_eq!(text, "\n[lock]\nfade_ms = 0\n");
        let text = unset(
            "[osd]\nenabled = false\n# Fading.\n\n[lock]\nfade_ms = 0\n",
            "osd.enabled",
        )
        .unwrap();
        assert_eq!(text, "[osd]\n# Fading.\n\n[lock]\nfade_ms = 0\n");
        let text = unset(
            "input = { natural_scroll = true }\n",
            "input.natural_scroll",
        )
        .unwrap();
        assert_eq!(text, "");
    }

    #[test]
    fn unset_in_dotted_keys_and_inline_tables() {
        let file =
            "# mine\ninput.natural_scroll = true\ninput.tap_to_click = false\nosd.enabled = true\n";
        assert_eq!(
            unset(file, "input.tap_to_click").unwrap(),
            "# mine\ninput.natural_scroll = true\nosd.enabled = true\n"
        );
        let file = "input = { natural_scroll = true, tap_to_click = false } # touchpad\n";
        assert_eq!(
            unset(file, "input.tap_to_click").unwrap(),
            "input = { natural_scroll = true } # touchpad\n"
        );
        assert_eq!(
            unset(file, "input.natural_scroll").unwrap(),
            "input = { tap_to_click = false } # touchpad\n"
        );
    }

    #[test]
    fn unset_of_a_missing_key_changes_nothing() {
        assert_eq!(unset(COMMENTED, "keyboard.layout").unwrap(), COMMENTED);
        assert_eq!(unset(COMMENTED, "input.click_method").unwrap(), COMMENTED);
        assert!(unset(COMMENTED, "input").is_err());
    }

    #[test]
    fn settings_say_which_keys_the_file_sets() {
        let file =
            "input.tap_to_click = false\n[output]\nscale = 1.5\n[shortcuts]\nmic_mute = \"\"\n";
        let settings = settings(file).unwrap();
        assert_eq!(settings.settings.output.scale, Some(1.5));
        assert!(!settings.settings.input.tap_to_click);
        assert_eq!(
            settings.in_file,
            ["commands.mic_mute", "input.tap_to_click", "output.scale"]
        );
        assert!(super::settings("[input]\nnatural_scrolling = true\n").is_err());
    }

    #[test]
    fn settings_json_has_every_setting() {
        let json = serde_json::to_value(settings("").unwrap()).unwrap();
        assert_eq!(json["settings"]["output"]["scale"], serde_json::Value::Null);
        assert_eq!(json["settings"]["input"]["tap_to_click"], true);
        assert_eq!(json["settings"]["panel"]["mode"], "auto-hide");
        assert_eq!(json["settings"]["night_light"]["from"], "20:00");
        assert_eq!(json["settings"]["night_light"]["to"], "06:00");
        assert_eq!(json["in_file"], serde_json::json!([]));
    }

    #[test]
    fn settings_text_marks_what_the_file_sets() {
        let text = settings_text(&settings("[osd]\nenabled = false\n").unwrap()).unwrap();
        assert!(text.contains("osd.enabled = false  # set\n"), "{text}");
        assert!(text.contains("input.tap_to_click = true  # default\n"));
        assert!(text.contains("# output.scale is not set\n"));
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rustwm-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn edit_file_creates_the_directory_and_file() {
        let dir = temp_dir("edit-create");
        let path = dir.join("rustwm").join("config.toml");
        edit_file(&path, |text| set(text, "osd.enabled", "false")).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[osd]\nenabled = false\n"
        );
        let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap()).unwrap().collect();
        assert_eq!(leftovers.len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn edit_file_leaves_the_file_alone_on_error() {
        let dir = temp_dir("edit-error");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(&path, COMMENTED).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        assert!(edit_file(&path, |text| set(text, "night_light.temperature", "100")).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), COMMENTED);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn edit_file_refuses_a_read_only_file() {
        let dir = temp_dir("edit-read-only");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(&path, COMMENTED).unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        let err = edit_file(&path, |text| set(text, "osd.enabled", "false")).unwrap_err();
        assert!(err.contains("read-only"), "{err}");
        assert_eq!(fs::read_to_string(&path).unwrap(), COMMENTED);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn monitor_settings() {
        let text = set("[output]\nscale = 1\n", "output.monitor.DP-1.scale", "1.5").unwrap();
        let text = set(&text, "output.monitor.eDP-1", "{ x = 0, y = 1440 }").unwrap();
        let settings = settings(&text).unwrap();
        assert_eq!(settings.settings.output.scale_of("DP-1"), Some(1.5));
        assert_eq!(
            settings.settings.output.monitor["eDP-1"].position(),
            Some((0, 1440))
        );
        let lines = settings_text(&settings).unwrap();
        assert!(lines.contains("output.monitor.DP-1.scale = 1.5  # set\n"));
        assert!(lines.contains("# output.monitor.DP-1.x is not set\n"));

        assert!(set(&text, "output.monitor.DP-1.x", "0").is_err());
    }

    #[test]
    fn a_position_added_to_a_monitor_with_a_scale() {
        let position = "{ x = 0, y = -10 }";
        for (old, new) in [
            (
                "[output.monitor.DP-1]\nscale = 1.5 # big\n",
                "[output.monitor.DP-1]\nscale = 1.5 # big\nx = 0\ny = -10\n",
            ),
            (
                "[output.monitor.DP-1]\nx = 5\ny = 5\nscale = 1.5\n",
                "[output.monitor.DP-1]\nx = 0\ny = -10\nscale = 1.5\n",
            ),
            (
                "[output.monitor]\nDP-1 = { scale = 1.5 }\n",
                "[output.monitor]\nDP-1 = { scale = 1.5, x = 0, y = -10 }\n",
            ),
        ] {
            assert_eq!(set(old, "output.monitor.DP-1", position).unwrap(), new);
        }
        let scaled = set("", "output.monitor.DP-1.scale", "1.5").unwrap();
        let placed = settings(&set(&scaled, "output.monitor.DP-1", position).unwrap()).unwrap();
        let monitor = &placed.settings.output.monitor["DP-1"];
        assert_eq!(
            (monitor.scale, monitor.position()),
            (Some(1.5), Some((0, -10)))
        );
    }
}
