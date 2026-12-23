//! `rustwm config` end to end, always on a config in a temporary directory.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

/// Runs `rustwm` with `args` and only `XDG_CONFIG_HOME` and `HOME` set,
/// both inside `home`, so it can never see the real config or a desktop.
fn rustwm(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rustwm"))
        .args(args)
        .env_clear()
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .output()
        .unwrap()
}

fn temp_home(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rustwm-cli-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

#[test]
fn set_get_and_unset() {
    let home = temp_home("set");
    let config = home.join("config").join("rustwm").join("config.toml");

    let output = rustwm(&home, &["config", "path"]);
    assert!(output.status.success());
    assert_eq!(stdout(&output), format!("{}\n", config.display()));

    assert!(
        rustwm(&home, &["config", "set", "input.natural_scroll", "true"])
            .status
            .success()
    );
    assert_eq!(
        fs::read_to_string(&config).unwrap(),
        "[input]\nnatural_scroll = true\n"
    );

    let output = rustwm(&home, &["config", "get", "--json"]);
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["settings"]["input"]["natural_scroll"], true);
    assert_eq!(json["in_file"], serde_json::json!(["input.natural_scroll"]));

    let output = rustwm(&home, &["config", "get"]);
    assert!(stdout(&output).contains("input.natural_scroll = true  # set\n"));

    assert!(
        rustwm(&home, &["config", "unset", "input.natural_scroll"])
            .status
            .success()
    );
    assert_eq!(fs::read_to_string(&config).unwrap(), "");
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn a_rejected_value_leaves_the_file_alone() {
    let home = temp_home("reject");
    let dir = home.join("config").join("rustwm");
    fs::create_dir_all(&dir).unwrap();
    let text = "# mine\n[night_light]\ntemperature = 3000\n";
    fs::write(dir.join("config.toml"), text).unwrap();

    let output = rustwm(&home, &["config", "set", "night_light.temperature", "100"]);
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("night_light.temperature is 100"), "{error}");
    assert_eq!(fs::read_to_string(dir.join("config.toml")).unwrap(), text);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn a_keyboard_that_does_not_exist_is_rejected() {
    let home = temp_home("keyboard");
    let dir = home.join("config").join("rustwm");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("config.toml");
    let set = |key: &str, value: &str| rustwm(&home, &["config", "set", key, value]);
    let text = "[keyboard]\nlayout = \"us,dk\"\n";
    fs::write(&file, text).unwrap();

    for (key, value) in [
        ("keyboard.layout", "\"nowhere\""),
        ("keyboard.layout", "\"us,nowhere\""),
        ("keyboard.variant", "\"nothing\""),
    ] {
        let output = set(key, value);
        assert_eq!(output.status.code(), Some(1), "{key} = {value}");
        let error = String::from_utf8(output.stderr).unwrap();
        assert_eq!(error.lines().count(), 1, "{error}");
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
    }

    // Two mistakes in the file can be corrected one after the other.
    fs::write(
        &file,
        "[keyboard]\nlayout = \"nowhere\"\nvariant = \"nothing\"\n",
    )
    .unwrap();
    assert!(set("keyboard.layout", "\"dk\"").status.success());
    assert!(set("keyboard.variant", "\"nodeadkeys\"").status.success());
    assert!(!set("keyboard.variant", "\"nothing\"").status.success());
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn unknown_commands_print_the_usage() {
    let home = temp_home("usage");
    for args in [&["config"][..], &["config", "set", "x"], &["--bogus"]] {
        let output = rustwm(&home, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(
            String::from_utf8(output.stderr)
                .unwrap()
                .starts_with("usage: rustwm")
        );
    }
    assert!(!home.join("config").exists());
    fs::remove_dir_all(home).unwrap();
}
