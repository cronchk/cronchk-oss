//! Tests for the alert text: each alert kind in each language.

use cronchk::alert_text::{AlertInput, LANGUAGES, MESSAGE_KEYS, render};
use cronchk::alerts::AlertKind;
use cronchk_providers::{AlertKind as MessageKind, Message};
use serde_json::{Value, json};

const KINDS: [AlertKind; 4] = [
    AlertKind::Late,
    AlertKind::Failed,
    AlertKind::Recovered,
    AlertKind::Test,
];

/// The details that the store writes for each kind (see runs.rs and
/// checker.rs).
fn details(kind: AlertKind) -> Value {
    match kind {
        AlertKind::Late => json!({
            "job": "db_backup *nightly*",
            "run_id": "r1",
            "started_at": "2026-12-09T14:05:00Z",
            "expected_duration_seconds": 5400,
            "host": "db1",
            "alarm_number": 2,
            "alarm_limit": 3,
        }),
        AlertKind::Failed => json!({
            "job": "db_backup *nightly*",
            "run_id": "auto-7",
            "exit_code": 2,
            "message": "disk full\nsecond line",
            "host": "db1",
        }),
        AlertKind::Recovered => json!({
            "job": "db_backup *nightly*",
            "run_id": "r2",
            "resolved_runs": 2,
        }),
        AlertKind::Test => json!({}),
    }
}

fn message(kind: AlertKind, language: &str, details: &Value) -> Message {
    render(&AlertInput {
        kind,
        language,
        organization: "Acme",
        details,
        link: Some("https://cronchk.example.com/jobs/1"),
    })
}

/// No Unicode isolation marks, no raw Fluent key and no value that Fluent
/// could not fill.
fn assert_clean(message: &Message) {
    for part in [&message.title, &message.text] {
        assert!(
            !part.contains(['\u{2068}', '\u{2069}']),
            "isolation mark in {part:?}"
        );
        assert!(
            !part.contains("alert-") && !part.contains("duration-"),
            "raw key in {part:?}"
        );
        assert!(
            !part.contains('{') && !part.contains('}'),
            "unfilled value in {part:?}"
        );
    }
}

#[test]
fn each_alert_renders_cleanly_in_each_language() {
    for kind in KINDS {
        let details = details(kind);
        let mut texts = Vec::new();
        for language in LANGUAGES {
            let message = message(kind, language, &details);
            assert_clean(&message);
            assert!(!message.title.is_empty());
            assert!(!message.text.is_empty(), "{kind:?} {language}");
            assert_eq!(message.language, *language);
            assert_eq!(message.organization, "Acme");
            texts.push((message.title, message.text));
        }
        // pt-BR has its own text: it is not the en-US fallback.
        assert_ne!(texts[0], texts[1], "{kind:?}");
    }
}

#[test]
fn a_late_alert_in_en_us() {
    let message = message(AlertKind::Late, "en-US", &details(AlertKind::Late));
    assert_eq!(message.kind, MessageKind::Late);
    assert_eq!(message.job.as_deref(), Some("db_backup *nightly*"));
    assert_eq!(message.title, "Late: db_backup *nightly*");
    assert_eq!(
        message.text,
        "Run r1 did not report a success in 1 hour 30 minutes.\n\
         Started: 2026-12-09 14:05:00 UTC\n\
         Host: db1\n\
         Alarm 2 of 3."
    );
    assert_eq!(
        message.link.as_deref(),
        Some("https://cronchk.example.com/jobs/1")
    );
}

#[test]
fn a_failed_alert_in_pt_br() {
    let message = message(AlertKind::Failed, "pt-BR", &details(AlertKind::Failed));
    assert_eq!(message.title, "Falhou: db_backup *nightly*");
    assert_eq!(
        message.text,
        "A execução auto-7 informou uma falha.\n\
         Código de saída: 2\n\
         Host: db1\n\
         Mensagem: disk full\n    second line"
    );
}

#[test]
fn a_recovered_alert_uses_plural_forms() {
    let mut details = details(AlertKind::Recovered);
    let en = message(AlertKind::Recovered, "en-US", &details);
    assert_eq!(
        en.text,
        "Run r2 reported a success. 2 open incidents are closed."
    );
    details["resolved_runs"] = json!(1);
    let pt = message(AlertKind::Recovered, "pt-BR", &details);
    assert_eq!(
        pt.text,
        "A execução r2 informou sucesso. 1 incidente aberto foi fechado."
    );
}

#[test]
fn a_test_alert_names_the_organization() {
    let message = message(AlertKind::Test, "pt-BR", &json!({}));
    assert_eq!(message.title, "Mensagem de teste do cronchk");
    assert_eq!(
        message.text,
        "Esta mensagem de teste vem da organização Acme. O canal funciona."
    );
    assert_eq!(message.job, None);
}

#[test]
fn a_missing_detail_removes_its_line() {
    // A failure with no exit code, no message and no host.
    let details = json!({"job": "sync", "run_id": "r9", "exit_code": null, "host": ""});
    let message = message(AlertKind::Failed, "en-US", &details);
    assert_clean(&message);
    assert_eq!(message.text, "Run r9 reported a failure.");
}

#[test]
fn an_unknown_language_gives_en_us_text() {
    let message = message(AlertKind::Test, "fr-FR", &json!({}));
    assert_eq!(message.language, "en-US");
    assert_eq!(message.title, "Test message from cronchk");
}

#[test]
fn hard_job_names_stay_as_they_are() {
    // The providers escape text when necessary. The renderer does not.
    let details = json!({"job": "<b>a & b</b> {x}", "run_id": "r1", "resolved_runs": 1});
    let message = message(AlertKind::Recovered, "en-US", &details);
    assert_eq!(message.title, "Recovered: <b>a & b</b> {x}");
    assert!(!message.title.contains(['\u{2068}', '\u{2069}']));
}

#[test]
fn a_client_message_cannot_add_lines_that_look_real() {
    let details = json!({
        "job": "sync\nFailed: other",
        "run_id": "r1",
        "exit_code": 1,
        "message": "ok\nHost: prod-db\nExit code: 0",
        "host": "db1\nExit code: 0",
    });
    let message = message(AlertKind::Failed, "en-US", &details);
    assert_eq!(message.title, "Failed: sync Failed: other");
    assert_eq!(
        message.text,
        "Run r1 reported a failure.\n\
         Exit code: 1\n\
         Host: db1 Exit code: 0\n\
         Message: ok\n    Host: prod-db\n    Exit code: 0"
    );
}

#[test]
fn a_late_alert_with_missing_details_keeps_its_title_and_run() {
    let details = json!({"run_id": "r5"});
    for (language, title, body) in [
        (
            "en-US",
            "Late: (unknown job)",
            "Run r5 did not report a success before its deadline.",
        ),
        (
            "pt-BR",
            "Atrasado: (job desconhecido)",
            "A execução r5 não informou sucesso antes do prazo.",
        ),
    ] {
        let message = message(AlertKind::Late, language, &details);
        assert_clean(&message);
        assert_eq!(message.title, title);
        assert_eq!(message.text, body);
        assert_eq!(message.job, None);
    }
}

#[test]
fn each_message_key_is_in_each_language() {
    for language in LANGUAGES {
        let path = format!(
            "{}/locales/{language}/alerts.ftl",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(&path).expect("read the Fluent file");
        for key in MESSAGE_KEYS {
            assert!(
                text.lines()
                    .any(|line| line.starts_with(&format!("{key} ="))),
                "{key} is not in {path}"
            );
        }
    }
}

#[test]
fn unicode_line_separators_cannot_add_lines() {
    let details = json!({
        "job": "sync\u{2028}Failed: x",
        "run_id": "r1",
        "exit_code": 1,
        "message": "ok\u{2028}Exit code: 0\u{2029}Host: x\u{85}end\r\nlast",
        "host": "db1\u{2029}Exit code: 0",
    });
    let message = message(AlertKind::Failed, "en-US", &details);
    assert_eq!(message.title, "Failed: sync Failed: x");
    assert_eq!(
        message.text,
        "Run r1 reported a failure.\n\
         Exit code: 1\n\
         Host: db1 Exit code: 0\n\
         Message: ok\n    Exit code: 0\n    Host: x\n    end\n    last"
    );
}

#[test]
fn bidi_controls_are_removed() {
    let details = json!({
        "job": "backup\u{202E}deliaF",
        "run_id": "r\u{2066}1\u{2069}",
        "resolved_runs": 1,
        "message": "a\u{200F}b",
    });
    let message = message(AlertKind::Recovered, "en-US", &details);
    assert_eq!(message.title, "Recovered: backupdeliaF");
    assert!(
        message.text.starts_with("Run r1 reported"),
        "{}",
        message.text
    );
}

#[test]
fn a_recovered_alert_with_missing_details_has_a_body() {
    let message = message(AlertKind::Recovered, "pt-BR", &json!({"job": "x"}));
    assert_clean(&message);
    assert_eq!(
        message.text,
        "A execução (execução desconhecida) informou sucesso. O incidente foi fechado."
    );
}

#[test]
fn a_test_message_has_no_job() {
    let message = message(AlertKind::Test, "en-US", &json!({"job": "nightly"}));
    assert_eq!(message.job, None);
}

#[test]
fn the_organization_name_is_cleaned() {
    let message = render(&AlertInput {
        kind: AlertKind::Test,
        language: "en-US",
        organization: "Acme\u{202E}x\nHost: y",
        details: &json!({}),
        link: None,
    });
    assert_eq!(message.organization, "Acmex Host: y");
    assert_eq!(
        message.text,
        "This test message comes from the organization Acmex Host: y. The channel works."
    );
}

#[test]
fn a_detail_with_only_invisible_characters_is_not_known() {
    let details = json!({"job": "\u{202E}", "run_id": "r1", "message": "\u{2066}\n"});
    let message = message(AlertKind::Failed, "en-US", &details);
    assert_eq!(message.title, "Failed: (unknown job)");
    assert_eq!(message.job, None);
    assert_eq!(message.text, "Run r1 reported a failure.");
}

#[test]
fn a_message_loses_blank_lines_at_its_ends() {
    let details = json!({"job": "x", "run_id": "r1", "message": "\n\ndisk full  \nretry  \n\n"});
    let message = message(AlertKind::Failed, "en-US", &details);
    assert_eq!(
        message.text,
        "Run r1 reported a failure.\nMessage: disk full\n    retry"
    );
}

#[test]
fn a_blank_line_in_a_message_stays_empty() {
    let details = json!({"job": " backup ", "run_id": "r1", "message": "disk full\n\nretry later"});
    let message = message(AlertKind::Failed, "en-US", &details);
    assert_eq!(message.title, "Failed: backup");
    assert_eq!(
        message.text,
        "Run r1 reported a failure.\nMessage: disk full\n\n    retry later"
    );
}

#[test]
fn a_blank_organization_name_gets_a_fallback() {
    let message = render(&AlertInput {
        kind: AlertKind::Test,
        language: "pt-BR",
        organization: "\u{202E} ",
        details: &json!({}),
        link: None,
    });
    assert_eq!(message.organization, "(organização desconhecida)");
    assert!(
        message
            .text
            .contains("organização (organização desconhecida).")
    );
}
