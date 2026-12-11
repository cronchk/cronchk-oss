//! Helpers for the security events in the log.
//!
//! Each security action writes one event with the log target `security` and
//! a fixed `event` field (for example `login_failed`), so that an operator can
//! filter them (`RUST_LOG=security=info`). An event never contains a
//! password, a token, an API key, a URL path or an email address. A failed
//! log-in shows a short tag of the email (`account`), so that the operator
//! can see many tries on one account.

use std::sync::OnceLock;

use hmac::{Hmac, Mac};
use sha2::Sha256;

/// A short tag for an account: the first 12 hex characters of an HMAC-SHA256
/// of the normalized email. The key is random for each process, so a person
/// who reads the log and has a list of emails cannot find the tag of an
/// email. The tag of an email is the same while the process runs, and changes
/// at each start.
pub fn account_tag(email: &str) -> String {
    static KEY: OnceLock<[u8; 32]> = OnceLock::new();
    let key = KEY.get_or_init(|| {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).expect("the operating system gives random bytes");
        key
    });
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(email.trim().to_lowercase().as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Replace the email addresses and the phone numbers in a text with
/// `<redacted>`, for a log line. Provider errors can quote a receiver (such
/// as `550 5.1.1 <ana@example.com>: Recipient address rejected`).
pub fn redact(text: &str) -> String {
    redact_phone_numbers(&redact_emails(text))
}

/// Replace the receiver of a delivery (such as a Telegram `@channel` or a
/// Slack channel) with `<receiver>`, then `redact` the text. A receiver of
/// fewer than 3 characters is not replaced: it would change other words.
pub fn redact_receiver(text: &str, receiver: &str) -> String {
    let receiver = receiver.trim();
    let mut text = replace_ignoring_ascii_case(text, receiver);
    // A provider can quote a channel name without its `@` or `#`.
    if let Some(name) = receiver.strip_prefix(['@', '#']) {
        text = replace_ignoring_ascii_case(&text, name);
    }
    redact(&text)
}

/// Replace each copy of `needle` (with any ASCII case) with `<receiver>`. A
/// needle of fewer than 3 characters is not replaced: it would change other
/// words.
fn replace_ignoring_ascii_case(text: &str, needle: &str) -> String {
    if needle.chars().count() < 3 {
        return text.to_owned();
    }
    // ASCII case changes keep each byte offset, so the offsets in the
    // lowercase copy are the offsets in the text.
    let lower_text = text.to_ascii_lowercase();
    let lower_needle = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (at, _) in lower_text.match_indices(&lower_needle) {
        out.push_str(&text[done..at]);
        out.push_str("<receiver>");
        done = at + lower_needle.len();
    }
    out.push_str(&text[done..]);
    out
}

/// The characters that end a word for the email check.
fn is_word_end(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '<' | '>' | '(' | ')' | '"' | '\'' | ',' | ';' | '[' | ']'
        )
}

fn redact_emails(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        // Keep the punctuation after the word, such as the period at the end
        // of a sentence.
        let core = word.trim_end_matches(['.', ':']);
        let is_email = core
            .split_once('@')
            .is_some_and(|(user, domain)| !user.is_empty() && domain.contains('.'));
        if is_email {
            out.push_str("<redacted>");
            out.push_str(&word[core.len()..]);
        } else {
            out.push_str(word);
        }
        word.clear();
    };
    for c in text.chars() {
        if is_word_end(c) {
            flush(&mut word, &mut out);
            out.push(c);
        } else {
            word.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

/// The least digits in a phone number.
const MIN_PHONE_DIGITS: usize = 7;

/// Replace each run of 7 or more digits that looks like a phone number. A run
/// can have spaces, dashes, dots and brackets between the digits, such as
/// `+55 11 91234-5678`. It starts with a digit or `+` after a character that
/// is not a letter or a digit, and it ends with a digit. An IPv4 address
/// stays.
fn redact_phone_numbers(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let starts =
            (c == '+' || c.is_ascii_digit()) && (i == 0 || !chars[i - 1].is_alphanumeric());
        if starts && let Some(end) = phone_number_end(&chars, i) {
            out.push_str("<redacted>");
            i = end;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// The end (exclusive) of a phone number that starts at `start`, if there is
/// one. A run with more than 15 digits (such as two numbers in a row) is
/// redacted too: too much redaction is safe in a log.
fn phone_number_end(chars: &[char], start: usize) -> Option<usize> {
    let is_separator = |c: char| matches!(c, ' ' | '-' | '.' | '(' | ')');
    let mut end = start + usize::from(chars[start] == '+');
    while end < chars.len() && (chars[end].is_ascii_digit() || is_separator(chars[end])) {
        end += 1;
    }
    loop {
        // The run ends with a digit.
        while end > start && !chars[end - 1].is_ascii_digit() {
            end -= 1;
        }
        if end == start {
            return None;
        }
        // A last group that goes on into a word (such as the date in
        // `2026-12-10T01`) is not part of the number: drop it.
        if chars.get(end).is_some_and(|c| c.is_alphanumeric()) {
            end = (start..end).rev().find(|&k| !chars[k].is_ascii_digit())?;
            continue;
        }
        break;
    }
    let digits = chars[start..end]
        .iter()
        .filter(|c| c.is_ascii_digit())
        .count();
    let run: String = chars[start..end].iter().collect();
    (digits >= MIN_PHONE_DIGITS && !is_ipv4(&run) && !starts_with_a_date(&run)).then_some(end)
}

/// True for a run that starts with a date such as `2026-12-10`.
fn starts_with_a_date(run: &str) -> bool {
    let bytes = run.as_bytes();
    bytes.len() >= 10
        && bytes[..10].iter().enumerate().all(|(i, byte)| match i {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

fn is_ipv4(run: &str) -> bool {
    run.parse::<std::net::Ipv4Addr>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_hides_emails() {
        assert_eq!(
            redact("550 5.1.1 <Ana@Example.com>: Recipient address rejected"),
            "550 5.1.1 <<redacted>>: Recipient address rejected"
        );
        assert_eq!(redact("to ana@example.com."), "to <redacted>.");
        assert_eq!(redact("a@b"), "a@b", "no domain with a dot");
    }

    #[test]
    fn redact_hides_phone_numbers() {
        for (text, redacted) in [
            (
                "Recipient phone number +5511912345678 not valid",
                "Recipient phone number <redacted> not valid",
            ),
            (
                "Recipient +55 11 91234 5678 is not a valid WhatsApp user",
                "Recipient <redacted> is not a valid WhatsApp user",
            ),
            ("call +1 (415) 555-0123.", "call <redacted>."),
            (
                "chat -1001234567890 not found",
                "chat -<redacted> not found",
            ),
            ("tel:415.555.0123", "tel:<redacted>"),
            // Two numbers in a row: more than 15 digits.
            (
                "recipient 5511912345678 131026 not allowed",
                "recipient <redacted> not allowed",
            ),
            // A number before a word that starts with a digit.
            ("to 5511912345678 2nd try", "to <redacted> 2nd try"),
        ] {
            assert_eq!(redact(text), redacted, "{text}");
        }
    }

    #[test]
    fn redact_receiver_hides_the_receiver() {
        assert_eq!(
            redact_receiver(
                "Bad Request: chat not found (@ops_private_alerts)",
                " @ops_private_alerts "
            ),
            "Bad Request: chat not found (<receiver>)"
        );
        assert_eq!(
            redact_receiver("550 <ana@example.com> rejected", "bia@example.com"),
            "550 <<redacted>> rejected"
        );
        assert_eq!(redact_receiver("HTTP 400", "40"), "HTTP 400");
        // Another case, and the name without its `@`.
        assert_eq!(
            redact_receiver("chat @Ops_Alerts or ops_alerts not found", "@ops_alerts"),
            "chat <receiver> or <receiver> not found"
        );
        assert_eq!(
            redact_receiver("channel_not_found: #Ops-Private", "#ops-private"),
            "channel_not_found: <receiver>"
        );
    }

    #[test]
    fn redact_keeps_codes_addresses_and_short_numbers() {
        for text in [
            "HTTP 400: code 131026",
            "5.4.5 daily limit",
            "550 5.1.1 rejected",
            "(#131030) not in the allowed list",
            "connect to 192.168.1.10:587 failed",
            "at 2026-12-10T01:02:25Z",
            "retry after 2026-12-10 01:02:25",
            "channel C0123456789 not found",
        ] {
            assert_eq!(redact(text), text);
        }
    }

    #[test]
    fn account_tags() {
        assert_eq!(
            account_tag(" Ana@Example.com "),
            account_tag("ana@example.com")
        );
        assert_eq!(account_tag("ana@example.com").len(), 12);
        assert_ne!(
            account_tag("ana@example.com"),
            account_tag("bia@example.com")
        );
        // The tag is not a plain hash of the email.
        use sha2::Digest;
        let plain: String = Sha256::digest(b"ana@example.com")
            .iter()
            .take(6)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_ne!(account_tag("ana@example.com"), plain);
    }
}
