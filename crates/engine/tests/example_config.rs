//! Tests for `cronchk.toml.example` (T21): the file is a valid config as it
//! is shipped and with each setting turned on, and it lists each setting.

use cronchk::config::{Config, SETTINGS};

fn example() -> String {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../cronchk.toml.example");
    std::fs::read_to_string(path).expect("read cronchk.toml.example")
}

/// The example with each setting turned on: `# name = value` and
/// `# [providers.x]` lines lose their `#`.
fn uncommented(text: &str) -> String {
    text.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("# ")?;
            let setting = rest
                .split_once(" = ")
                .is_some_and(|(name, _)| name.chars().all(|c| c.is_ascii_lowercase() || c == '_'));
            (setting || rest.starts_with("[providers.")).then(|| rest.to_string())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_example_is_valid_as_it_is_shipped() {
    let env = |name: &str| match name {
        "CRONCHK_DATABASE_URL" => Some("postgres://cronchk:secret@localhost/cronchk".to_string()),
        "CRONCHK_PUBLIC_URL" => Some("https://cronchk.example.com".to_string()),
        _ => None,
    };
    let config = Config::from_toml(&example(), env).expect("valid example");
    assert!(config.providers.is_empty(), "each provider is a comment");
}

#[test]
fn the_example_is_valid_with_each_setting_turned_on() {
    let text = uncommented(&example());
    assert!(text.contains("[providers.email]"), "{text}");
    let env = |name: &str| match name {
        "CRONCHK_TELEGRAM_TOKEN" => Some("123456:test-token".to_string()),
        "CRONCHK_SMTP_PASSWORD" => Some("smtp-password".to_string()),
        "CRONCHK_WATCHDOG_URL" => Some("https://hc.example.com/ping/key".to_string()),
        "CRONCHK_METRICS_TOKEN" => Some("0123456789abcdef0123456789abcdef".to_string()),
        _ => None,
    };
    let config = Config::from_toml(&text, env).expect("valid example with each setting on");
    assert_eq!(config.providers.len(), 2);
    assert!(config.metrics_listen.is_some());
}

#[test]
fn the_example_lists_each_setting() {
    let text = example();
    for setting in SETTINGS.iter().filter(|setting| **setting != "providers") {
        assert!(
            text.contains(&format!("# {setting} = "))
                || text.contains(&format!("# {setting}_env = ")),
            "cronchk.toml.example has no {setting}"
        );
    }
}
