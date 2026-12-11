//! Tests for the website (T25, `website/`): each page has an en-US and a
//! pt-BR file, each template text has both languages, the configuration page
//! lists each setting, and the content uses template syntax only in raw
//! blocks. `scripts/check-links.sh` checks the links of the built site.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cronchk::config::SETTINGS;

fn website() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../website")
}

/// Each Markdown file under `content/`, as a path from `content/`.
fn content_files() -> Vec<PathBuf> {
    fn walk(folder: &Path, root: &Path, files: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(folder).expect("read a content folder") {
            let path = entry.expect("a folder entry").path();
            if path.is_dir() {
                walk(&path, root, files);
            } else if path.extension().is_some_and(|extension| extension == "md") {
                files.push(
                    path.strip_prefix(root)
                        .expect("under content")
                        .to_path_buf(),
                );
            }
        }
    }
    let root = website().join("content");
    let mut files = Vec::new();
    walk(&root, &root, &mut files);
    files.sort();
    files
}

/// The pt-BR file of an en-US file: `page.md` gives `page.pt-BR.md`.
fn pt_br(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let stem = name.strip_suffix(".md")?;
    (!stem.ends_with(".pt-BR")).then(|| path.with_file_name(format!("{stem}.pt-BR.md")))
}

#[test]
fn each_page_has_an_en_us_and_a_pt_br_file() {
    let files: BTreeSet<PathBuf> = content_files().into_iter().collect();
    assert!(files.len() >= 4, "the site has pages: {files:?}");
    let en_us: Vec<&PathBuf> = files.iter().filter(|path| pt_br(path).is_some()).collect();
    for path in &en_us {
        let pair = pt_br(path).expect("a pt-BR name");
        assert!(
            files.contains(&pair),
            "{} has no pt-BR file",
            path.display()
        );
    }
    // And no pt-BR file without its en-US file.
    assert_eq!(files.len(), en_us.len() * 2, "{files:?}");
}

#[test]
fn each_template_text_has_both_languages() {
    let text = std::fs::read_to_string(website().join("config.toml")).expect("read config.toml");
    let config: toml::Table = toml::from_str(&text).expect("valid TOML");
    let keys = |table: Option<&toml::Value>| -> BTreeSet<String> {
        table
            .and_then(toml::Value::as_table)
            .expect("a translations table")
            .keys()
            .cloned()
            .collect()
    };
    let en_us = keys(config.get("translations"));
    let pt_br = keys(
        config
            .get("languages")
            .and_then(|languages| languages.get("pt-BR"))
            .and_then(|language| language.get("translations")),
    );
    assert!(!en_us.is_empty());
    assert_eq!(en_us, pt_br);
}

#[test]
fn the_configuration_page_lists_each_setting() {
    for name in ["configuration.md", "configuration.pt-BR.md"] {
        let path = website().join("content/docs").join(name);
        let text = std::fs::read_to_string(&path).expect("read the configuration page");
        for setting in SETTINGS {
            let written = if *setting == "providers" {
                "`[providers.".to_string()
            } else {
                format!("| `{setting}` |")
            };
            assert!(text.contains(&written), "{name} does not list {setting}");
        }
    }
}

/// The text outside the raw blocks, with no raw tags: `{% raw %}` and
/// `{% endraw %}`, also with whitespace control (`{%- raw -%}`) and with no
/// spaces (`{%raw%}`). `None` for a raw block with no end.
fn outside_raw_blocks(text: &str) -> Option<String> {
    /// The place and the end of the next tag `name`, from `from`.
    fn find_tag(text: &str, from: usize, name: &str) -> Option<(usize, usize)> {
        let mut at = from;
        while let Some(found) = text[at..].find("{%") {
            let start = at + found;
            let end = start + text[start..].find("%}")? + 2;
            let inner =
                text[start + 2..end - 2].trim_matches(|c: char| c == '-' || c.is_whitespace());
            if inner == name {
                return Some((start, end));
            }
            at = start + 2;
        }
        None
    }
    let mut outside = String::new();
    let mut at = 0;
    while let Some((start, end)) = find_tag(text, at, "raw") {
        outside.push_str(&text[at..start]);
        let (_, close) = find_tag(text, end, "endraw")?;
        at = close;
    }
    outside.push_str(&text[at..]);
    Some(outside)
}

#[test]
fn raw_blocks_allow_each_form_of_the_tags() {
    assert_eq!(
        outside_raw_blocks(
            "a {% raw %}{{1}}{% endraw %} b {%- raw -%}{{2}}{%- endraw -%} c {%raw%}{%x%}{%endraw%}"
        ),
        Some("a  b  c ".to_string())
    );
    assert_eq!(outside_raw_blocks("a {% raw %}{{1}}"), None);
    assert_eq!(outside_raw_blocks("no tags"), Some("no tags".to_string()));
}

#[test]
fn the_content_uses_template_syntax_only_in_raw_blocks() {
    // Zola renders the Markdown with its template engine: `{{ 1 }}` in a page
    // becomes `1`, and `{# … #}` is a comment. Text such as the GitHub Actions
    // values (`${{ vars.CRONCHK_URL }}`) must be in a raw block.
    for path in content_files() {
        let text = std::fs::read_to_string(website().join("content").join(&path))
            .expect("read a content file");
        // The front matter is data, not rendered.
        let body = text
            .strip_prefix("+++")
            .and_then(|rest| rest.split_once("\n+++"))
            .map_or(text.as_str(), |(_, body)| body);
        let outside = outside_raw_blocks(body)
            .unwrap_or_else(|| panic!("{}: a raw block with no end", path.display()));
        // `{#` starts a comment, such as in the bash `${#files[@]}`.
        for syntax in ["{{", "{%", "{#"] {
            assert!(
                !outside.contains(syntax),
                "{}: `{syntax}` outside a raw block",
                path.display()
            );
        }
    }
}
