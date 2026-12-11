//! Alert text: render a stored alert as a provider `Message` in the language
//! of the organization.
//!
//! The text is in the Fluent files in `locales/` (`alerts.ftl`), apart from
//! the code, so that custom templates can come later. Unicode isolation
//! marks are off: the providers send plain text, and the marks would show as
//! odd characters in some clients.

use std::borrow::Cow;
use std::collections::HashMap;

use chrono::{DateTime, SecondsFormat};
use cronchk_providers::{AlertKind as MessageKind, Message};
use fluent_templates::fluent_bundle::FluentValue;
use fluent_templates::{LanguageIdentifier, Loader};
use serde_json::Value;

use crate::alerts::AlertKind;

pub use crate::i18n::LANGUAGES;
use crate::i18n::{LOCALES, language};

/// An alert to render.
#[derive(Clone, Copy, Debug)]
pub struct AlertInput<'a> {
    pub kind: AlertKind,
    /// The language of the organization (`en-US` or `pt-BR`).
    pub language: &'a str,
    /// The organization name.
    pub organization: &'a str,
    /// The `details` of the alert row.
    pub details: &'a Value,
    /// A link to the job page or to the dashboard.
    pub link: Option<&'a str>,
}

/// Fluent arguments.
type Args<'a> = HashMap<Cow<'static, str>, FluentValue<'a>>;

/// Render an alert as a message.
pub fn render(input: &AlertInput<'_>) -> Message {
    let text = Text {
        language: language(input.language),
        details: input.details,
    };
    // The organization name is user text too: clean it as the details.
    let organization = not_blank(one_line(input.organization))
        .unwrap_or_else(|| text.lookup("alert-unknown-organization", &Args::new()));
    let job = text.string("job");
    // A title always has a job name: "(unknown job)" when it is not known.
    let job_name = Some(
        job.clone()
            .unwrap_or_else(|| text.lookup("alert-unknown-job", &Args::new())),
    );
    // A body always has a run: "(unknown run)" when it is not known.
    let run_id = Some(
        text.string("run_id")
            .unwrap_or_else(|| text.lookup("alert-unknown-run", &Args::new())),
    );
    let (title, lines) = match input.kind {
        AlertKind::Late => {
            let expected = text
                .number("expected_duration_seconds")
                .map(|seconds| text.duration(seconds));
            (
                text.line("alert-late-title", &[("job", job_name.clone())]),
                vec![
                    // With no expected duration, keep the run with a shorter
                    // text.
                    text.line(
                        "alert-late-body",
                        &[("run_id", run_id.clone()), ("expected", expected)],
                    )
                    .or_else(|| {
                        text.line("alert-late-body-no-duration", &[("run_id", run_id.clone())])
                    }),
                    text.line("alert-started", &[("started_at", text.time("started_at"))]),
                    text.line("alert-host", &[("host", text.string("host"))]),
                    text.number_line(
                        "alert-alarm-count",
                        &[
                            ("alarm_number", "alarm_number"),
                            ("alarm_limit", "alarm_limit"),
                        ],
                    ),
                ],
            )
        }
        AlertKind::Failed => (
            text.line("alert-failed-title", &[("job", job_name.clone())]),
            vec![
                text.line("alert-failed-body", &[("run_id", run_id.clone())]),
                text.number_line("alert-exit-code", &[("exit_code", "exit_code")]),
                text.line("alert-host", &[("host", text.string("host"))]),
                // The message from the client goes last. Its other lines are
                // indented, so that they cannot look like the lines above.
                text.line("alert-message", &[("message", text.multi_line("message"))]),
            ],
        ),
        AlertKind::Recovered => (
            text.line("alert-recovered-title", &[("job", job_name.clone())]),
            vec![
                text.mixed_line(
                    "alert-recovered-body",
                    &[("run_id", run_id.clone())],
                    &[("resolved_runs", "resolved_runs")],
                )
                .or_else(|| text.line("alert-recovered-body-short", &[("run_id", run_id.clone())])),
            ],
        ),
        AlertKind::Test => (
            text.line("alert-test-title", &[]),
            vec![text.line(
                "alert-test-body",
                &[("organization", Some(organization.clone()))],
            )],
        ),
    };
    Message {
        kind: message_kind(input.kind),
        language: text.language.to_string(),
        organization,
        // A test message has no job.
        job: job.filter(|_| input.kind != AlertKind::Test),
        title: title.unwrap_or_default(),
        text: lines.into_iter().flatten().collect::<Vec<_>>().join("\n"),
        link: input.link.map(str::to_string),
    }
}

/// The secret of a receiver confirmation (security F02).
#[derive(Clone, Copy, Debug)]
pub enum ConfirmationSecret<'a> {
    /// The link of an email confirmation.
    Link(&'a str),
    /// The code of a WhatsApp confirmation.
    Code(&'a str),
}

/// A receiver confirmation to render.
#[derive(Clone, Copy, Debug)]
pub struct ConfirmationInput<'a> {
    /// The language of the organization (`en-US` or `pt-BR`).
    pub language: &'a str,
    /// The organization name.
    pub organization: &'a str,
    pub secret: ConfirmationSecret<'a>,
    /// The days until the secret stops working.
    pub days: i64,
}

/// Render the message that asks a receiver to confirm the alerts of an
/// organization. It goes as a test message: the provider interface has no
/// other kind for a message that is not an alert.
pub fn render_confirmation(input: &ConfirmationInput<'_>) -> Message {
    static NO_DETAILS: Value = Value::Null;
    let text = Text {
        language: language(input.language),
        details: &NO_DETAILS,
    };
    let organization = not_blank(one_line(input.organization))
        .unwrap_or_else(|| text.lookup("alert-unknown-organization", &Args::new()));
    let mut args = Args::from([
        (
            Cow::Borrowed("organization"),
            FluentValue::from(organization.clone()),
        ),
        (Cow::Borrowed("days"), FluentValue::from(input.days)),
    ]);
    let (title_key, body_key, link) = match input.secret {
        ConfirmationSecret::Link(link) => (
            "confirm-email-title",
            "confirm-email-body",
            Some(link.to_string()),
        ),
        ConfirmationSecret::Code(code) => {
            args.insert(Cow::Borrowed("code"), FluentValue::from(code.to_string()));
            ("confirm-whatsapp-title", "confirm-whatsapp-body", None)
        }
    };
    Message {
        kind: MessageKind::Test,
        language: text.language.to_string(),
        title: text.lookup(title_key, &args),
        text: text.lookup(body_key, &args),
        organization,
        job: None,
        link,
    }
}

fn message_kind(kind: AlertKind) -> MessageKind {
    match kind {
        AlertKind::Late => MessageKind::Late,
        AlertKind::Failed => MessageKind::Failed,
        AlertKind::Recovered => MessageKind::Recovered,
        AlertKind::Test => MessageKind::Test,
    }
}

/// The Fluent messages that the code uses. A test checks that each is in
/// each `alerts.ftl` file.
pub const MESSAGE_KEYS: &[&str] = &[
    "alert-late-title",
    "alert-late-body",
    "alert-late-body-no-duration",
    "alert-alarm-count",
    "alert-failed-title",
    "alert-failed-body",
    "alert-exit-code",
    "alert-message",
    "alert-recovered-title",
    "alert-recovered-body",
    "alert-recovered-body-short",
    "alert-test-title",
    "alert-test-body",
    "alert-started",
    "alert-host",
    "alert-unknown-job",
    "alert-unknown-run",
    "alert-unknown-organization",
    "confirm-email-title",
    "confirm-email-body",
    "confirm-whatsapp-title",
    "confirm-whatsapp-body",
    "duration-days",
    "duration-hours",
    "duration-minutes",
    "duration-seconds",
];

/// User text on one line: no bidi controls, and each line break or other
/// control character becomes a space.
fn one_line(text: &str) -> String {
    text.chars()
        .filter(|c| !is_bidi_control(*c))
        .map(|c| if is_line_break(c) { ' ' } else { c })
        .collect()
}

/// The text with no white space at its ends, or `None` for a text that is
/// empty or has only white space (after the cleanup).
fn not_blank(text: String) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Characters that many clients show as a line break: control characters,
/// and the Unicode line and paragraph separators.
fn is_line_break(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

/// The bidirectional controls. With the isolation marks off, they could
/// turn the text after a value around (such as a job name that shows as
/// "Failed").
fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// Reads the alert details and looks up the Fluent messages.
struct Text<'a> {
    language: LanguageIdentifier,
    details: &'a Value,
}

impl Text<'_> {
    /// A text detail that is not empty, on one line: each control character
    /// (such as a line break) becomes a space.
    fn string(&self, key: &str) -> Option<String> {
        not_blank(one_line(&self.raw_string(key)?))
    }

    /// Lines after the first get an indent. A blank line stays empty.
    fn indent(lines: &[&str]) -> String {
        let mut out = String::new();
        for (index, line) in lines.iter().enumerate() {
            if index > 0 {
                out.push('\n');
                if !line.is_empty() {
                    out.push_str("    ");
                }
            }
            out.push_str(line);
        }
        out
    }

    /// A text detail that can have more than one line. The lines after the
    /// first are indented, so that they cannot look like the lines of the
    /// alert. Other control characters become spaces.
    fn multi_line(&self, key: &str) -> Option<String> {
        let text = self.raw_string(key)?;
        let clean: String = text
            .replace("\r\n", "\n")
            .chars()
            .filter(|c| !is_bidi_control(*c))
            .map(|c| match c {
                '\n' | '\r' | '\u{2028}' | '\u{2029}' | '\u{85}' => '\n',
                c if c.is_control() => ' ',
                c => c,
            })
            .collect();
        let lines: Vec<&str> = clean
            .trim_matches('\n')
            .split('\n')
            .map(str::trim_end)
            .collect();
        not_blank(Self::indent(&lines))
    }

    fn raw_string(&self, key: &str) -> Option<String> {
        match self.details.get(key)? {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        }
    }

    /// A whole number detail.
    fn number(&self, key: &str) -> Option<i64> {
        self.details.get(key)?.as_i64()
    }

    /// A time detail (RFC 3339), shown as `2026-12-09 14:05:00 UTC`.
    fn time(&self, key: &str) -> Option<String> {
        let text = self.string(key)?;
        Some(match DateTime::parse_from_rfc3339(&text) {
            Ok(time) => time
                .to_utc()
                .to_rfc3339_opts(SecondsFormat::Secs, true)
                .replace('T', " ")
                .replace('Z', " UTC"),
            Err(_) => text,
        })
    }

    /// A duration in words: the largest unit that is not 0 and the unit just
    /// below it (when that unit is not 0), such as `1 hour 30 minutes`.
    /// Smaller units are left out: the duration is rounded down.
    fn duration(&self, seconds: i64) -> String {
        const UNITS: [(&str, i64); 4] = [
            ("duration-days", 86_400),
            ("duration-hours", 3_600),
            ("duration-minutes", 60),
            ("duration-seconds", 1),
        ];
        let seconds = seconds.max(0);
        let mut parts = Vec::new();
        if let Some(first) = UNITS.iter().position(|(_, size)| seconds >= *size) {
            let mut rest = seconds;
            for (key, size) in UNITS.iter().skip(first).take(2) {
                let count = rest / size;
                rest %= size;
                if count > 0 {
                    parts.push(self.lookup(key, &Args::from([("count".into(), count.into())])));
                }
            }
        }
        if parts.is_empty() {
            parts.push(self.lookup(
                "duration-seconds",
                &Args::from([("count".into(), 0.into())]),
            ));
        }
        parts.join(" ")
    }

    /// A line with text values. No line when a value is not known.
    fn line(&self, key: &str, values: &[(&'static str, Option<String>)]) -> Option<String> {
        self.mixed_line(key, values, &[])
    }

    /// A line with number values from the details. No line when a value is
    /// not known.
    fn number_line(&self, key: &str, numbers: &[(&'static str, &str)]) -> Option<String> {
        self.mixed_line(key, &[], numbers)
    }

    /// A line with text values and number values (number values select the
    /// plural forms). No line when a value is not known.
    fn mixed_line(
        &self,
        key: &str,
        values: &[(&'static str, Option<String>)],
        numbers: &[(&'static str, &str)],
    ) -> Option<String> {
        let mut args = Args::new();
        for (name, value) in values {
            args.insert(Cow::Borrowed(*name), value.clone()?.into());
        }
        for (name, detail) in numbers {
            args.insert(Cow::Borrowed(*name), self.number(detail)?.into());
        }
        Some(self.lookup(key, &args))
    }

    fn lookup(&self, key: &str, args: &Args<'_>) -> String {
        debug_assert!(MESSAGE_KEYS.contains(&key), "{key} is not in MESSAGE_KEYS");
        LOCALES
            .try_lookup_with_args(&self.language, key, args)
            .unwrap_or_else(|| {
                tracing::warn!(key, language = %self.language, "a Fluent message is missing");
                key.to_string()
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(language: &str) -> Text<'static> {
        static NULL: Value = Value::Null;
        Text {
            language: super::language(language),
            details: &NULL,
        }
    }

    #[test]
    fn durations() {
        let en = text("en-US");
        assert_eq!(en.duration(0), "0 seconds");
        assert_eq!(en.duration(1), "1 second");
        assert_eq!(en.duration(900), "15 minutes");
        assert_eq!(en.duration(5_400), "1 hour 30 minutes");
        assert_eq!(en.duration(3_601), "1 hour");
        assert_eq!(en.duration(3_660), "1 hour 1 minute");
        assert_eq!(en.duration(86_401), "1 day");
        assert_eq!(en.duration(90_061), "1 day 1 hour");
        assert_eq!(en.duration(59), "59 seconds");
        let pt = text("pt-BR");
        assert_eq!(pt.duration(7_260), "2 horas 1 minuto");
        assert_eq!(pt.duration(0), "0 segundos");
        assert_eq!(pt.duration(1), "1 segundo");
    }

    #[test]
    fn an_unknown_language_gives_en_us() {
        assert_eq!(language("fr-FR").to_string(), "en-US");
        assert_eq!(language("pt-BR").to_string(), "pt-BR");
        assert_eq!(language("").to_string(), "en-US");
    }
}
