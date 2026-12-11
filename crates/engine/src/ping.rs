//! Parse and check the body of a ping (`POST /api/v1/ping`).
//!
//! PROPOSAL.md, "Public API", gives the fields. The parser collects all
//! problems, so that one response can tell the client about all of them.

use std::fmt;
use std::time::Duration;

use serde_json::{Map, Value};

/// The shortest expected duration.
pub const MIN_EXPECTED: Duration = Duration::from_secs(5);
/// The longest expected duration, and the longest grace.
pub const MAX_DURATION: Duration = Duration::from_secs(35 * 24 * 60 * 60);
/// The maximum length of a job name and of a run name, in characters.
pub const MAX_NAME_CHARS: usize = 100;
/// The maximum length of a host name, in characters.
pub const MAX_HOST_CHARS: usize = 255;
/// The maximum number of tags.
pub const MAX_TAGS: usize = 10;
/// The maximum length of a tag, in characters.
pub const MAX_TAG_CHARS: usize = 50;
/// The message is cut to this number of characters.
pub const MAX_MESSAGE_CHARS: usize = 1_000;
/// The maximum size of the metadata as JSON, in bytes, with the unknown fields.
pub const MAX_METADATA_BYTES: usize = 4 * 1024;

/// Run names that the engine makes start with this prefix. Clients cannot use it.
pub const ENGINE_RUN_ID_PREFIX: &str = "auto-";

/// The fields that the API knows. Other fields go into the metadata.
const KNOWN_FIELDS: &[&str] = &[
    "job",
    "script",
    "expected_duration",
    "event",
    "run_id",
    "grace",
    "host",
    "tags",
    "message",
    "exit_code",
    "metadata",
];

/// What happened to the job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The job started.
    Start,
    /// The job ended with a success.
    Success,
    /// The job ended with a failure.
    Fail,
}

/// A ping after all checks.
#[derive(Clone, Debug, PartialEq)]
pub struct Ping {
    /// The job name.
    pub job: String,
    /// What happened.
    pub event: Event,
    /// The run name, if the client gave one.
    pub run_id: Option<String>,
    /// The expected duration. A start always has one.
    pub expected: Option<Duration>,
    /// Extra time before the deadline.
    pub grace: Duration,
    /// The machine or pod name. Empty if not given.
    pub host: String,
    /// The tags, with no duplicates.
    pub tags: Vec<String>,
    /// Free text, cut to `MAX_MESSAGE_CHARS` characters.
    pub message: String,
    /// The exit status of the process.
    pub exit_code: Option<i32>,
    /// The metadata object, with the unknown fields of the body.
    pub metadata: Option<Map<String, Value>>,
}

/// The problems in a ping body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PingError {
    /// One message for each problem.
    pub errors: Vec<String>,
}

impl fmt::Display for PingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.errors.join("; "))
    }
}

impl std::error::Error for PingError {}

/// Parse a duration: a number of seconds (`900`), or text with whole numbers
/// and the units `s`, `m`, `h` and `d` (`90s`, `15m`, `1h30m`, `2d`).
pub fn parse_duration(text: &str) -> Result<Duration, String> {
    let text = text.trim();
    let bad = || {
        // Show a short, escaped copy of the text: it comes from the client.
        let mut shown: String = text.chars().take(40).collect();
        if text.chars().count() > 40 {
            shown.push('…');
        }
        format!("{shown:?} is not a duration such as 90s, 15m, 1h30m or 2d")
    };
    if text.is_empty() {
        return Err(bad());
    }
    if text.bytes().all(|b| b.is_ascii_digit()) {
        return text
            .parse::<u64>()
            .map(Duration::from_secs)
            .map_err(|_| bad());
    }
    let mut total: u64 = 0;
    let mut number: Option<u64> = None;
    let mut last_unit = u8::MAX;
    for byte in text.bytes() {
        if byte.is_ascii_digit() {
            let digit = u64::from(byte - b'0');
            number = Some(
                number
                    .unwrap_or(0)
                    .checked_mul(10)
                    .and_then(|n| n.checked_add(digit))
                    .ok_or_else(bad)?,
            );
            continue;
        }
        let (rank, seconds) = match byte {
            b'd' => (0, 86_400),
            b'h' => (1, 3_600),
            b'm' => (2, 60),
            b's' => (3, 1),
            _ => return Err(bad()),
        };
        // Each unit comes one time, from the largest to the smallest.
        if last_unit != u8::MAX && rank <= last_unit {
            return Err(bad());
        }
        last_unit = rank;
        let value = number.take().ok_or_else(bad)?;
        total = value
            .checked_mul(seconds)
            .and_then(|v| total.checked_add(v))
            .ok_or_else(bad)?;
    }
    if number.is_some() {
        // A number with no unit after the units, such as "1h30".
        return Err(bad());
    }
    Ok(Duration::from_secs(total))
}

/// Parse and check a ping body.
///
/// The body is decoded as UTF-8 with replacement characters first, so that a
/// character that a client cut in the middle does not fail the ping.
pub fn parse_ping(body: &[u8]) -> Result<Ping, PingError> {
    // If the body is not valid UTF-8, the decode puts U+FFFD in place of the
    // bad bytes. Names must then fail, because they must match exactly.
    //
    // Known limits: the check is for the whole body, so one bad byte (for
    // example in a message that was cut) also fails a name that holds a real
    // U+FFFD. And serde_json refuses a JSON escape that a client cut in the
    // middle of a surrogate pair (such as "\ud83d"). cronchk.sh sends raw
    // UTF-8, not escapes, so it does not cause this case.
    let replaced = std::str::from_utf8(body).is_err();
    let decoded = String::from_utf8_lossy(body);
    // Some clients put a byte order mark before the JSON.
    let text = decoded.strip_prefix('\u{FEFF}').unwrap_or(&decoded);
    let fields = match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(fields)) => fields,
        Ok(_) => return Err(one("the body must be a JSON object")),
        Err(error) => return Err(one(&format!("the body is not valid JSON: {error}"))),
    };
    let mut parser = Parser {
        fields: &fields,
        replaced,
        errors: Vec::new(),
    };

    let job = parser.job();
    let event = parser.event();
    let run_id = parser.name("run_id");
    // A start cannot use the engine prefix, so its name never collides with
    // a name that the engine makes. A success or a fail can use it to name a
    // run that the engine named.
    if event == Some(Event::Start)
        && run_id
            .as_deref()
            .is_some_and(|id| id.starts_with(ENGINE_RUN_ID_PREFIX))
    {
        parser.error(format!(
            "run_id: names that start with {ENGINE_RUN_ID_PREFIX} are kept for the engine"
        ));
    }
    // A success or a fail does not use the durations. Ignore them, so that a
    // client can send one body template for all events.
    let ends_a_run = matches!(event, Some(Event::Success | Event::Fail));
    let (expected, grace) = if ends_a_run {
        (None, None)
    } else {
        (
            parser.duration("expected_duration"),
            parser.duration("grace"),
        )
    };
    let host = parser.text("host", MAX_HOST_CHARS);
    let tags = parser.tags();
    let message = parser.message();
    let exit_code = parser.exit_code();
    let metadata = parser.metadata();

    // Range checks that need the event.
    if let Some(expected) = expected {
        if expected < MIN_EXPECTED || expected > MAX_DURATION {
            parser.error("expected_duration: must be from 5 seconds to 35 days");
        }
    } else if event == Some(Event::Start) && !parser.has_error("expected_duration") {
        // With a bad event, the intent is not known: report only the event.
        parser.error("expected_duration: missing value. A start needs the expected duration");
    }
    if grace.is_some_and(|grace| grace > MAX_DURATION) {
        parser.error("grace: must be 35 days or less");
    }

    if !parser.errors.is_empty() {
        return Err(PingError {
            errors: parser.errors,
        });
    }
    let expected = expected.map(whole_seconds);
    let grace = grace.map(whole_seconds);
    Ok(Ping {
        job: job.unwrap_or_default(),
        event: event.unwrap_or(Event::Start),
        run_id,
        expected,
        grace: grace.unwrap_or_default(),
        host: host.unwrap_or_default(),
        tags,
        message,
        exit_code,
        metadata,
    })
}

/// Round a duration up to whole seconds, so that a deadline is never earlier
/// than the client asked.
fn whole_seconds(duration: Duration) -> Duration {
    let extra = u64::from(duration.subsec_nanos() > 0);
    Duration::from_secs(duration.as_secs().saturating_add(extra))
}

fn one(message: &str) -> PingError {
    PingError {
        errors: vec![message.to_string()],
    }
}

/// Reads the fields of the body and collects the problems.
struct Parser<'a> {
    fields: &'a Map<String, Value>,
    /// True if the body was not valid UTF-8 and the decode replaced bytes.
    replaced: bool,
    errors: Vec<String>,
}

impl Parser<'_> {
    fn error(&mut self, message: impl Into<String>) {
        self.errors.push(message.into());
    }

    fn has_error(&self, field: &str) -> bool {
        self.errors
            .iter()
            .any(|e| e.starts_with(&format!("{field}:")))
    }

    /// The value of a field. A `null` value counts as not given.
    fn get(&self, field: &str) -> Option<&Value> {
        self.fields.get(field).filter(|value| !value.is_null())
    }

    /// True if the field has a value. A `null` value and a string that is
    /// empty after a trim count as not given.
    fn given(&self, field: &str) -> bool {
        match self.get(field) {
            None => false,
            Some(Value::String(text)) => !text.trim().is_empty(),
            Some(_) => true,
        }
    }

    /// A string field, with spaces removed at the ends, with a length limit and
    /// no control characters. An empty string counts as not given.
    fn text(&mut self, field: &str, max_chars: usize) -> Option<String> {
        let value = match self.get(field)? {
            Value::String(value) => value.trim().to_string(),
            _ => {
                self.error(format!("{field}: must be a string"));
                return None;
            }
        };
        self.check_text(field, value, max_chars)
    }

    fn check_text(&mut self, field: &str, value: String, max_chars: usize) -> Option<String> {
        if value.is_empty() {
            return None;
        }
        if value.chars().count() > max_chars {
            self.error(format!("{field}: must be {max_chars} characters or less"));
            return None;
        }
        if value.chars().any(char::is_control) {
            self.error(format!("{field}: must not contain control characters"));
            return None;
        }
        if self.replaced && value.contains(char::REPLACEMENT_CHARACTER) {
            // The body had bytes that are not UTF-8 here. Names must match
            // exactly, so do not change them.
            self.error(format!("{field}: must be valid UTF-8 text"));
            return None;
        }
        Some(value)
    }

    /// A run name: a string, or a number that becomes a string.
    fn name(&mut self, field: &str) -> Option<String> {
        match self.get(field)? {
            // Only whole numbers. A float (17.0) or a very large number would
            // not give the same text as the client meant.
            Value::Number(number) if number.is_i64() || number.is_u64() => {
                let value = number.to_string();
                self.check_text(field, value, MAX_NAME_CHARS)
            }
            Value::String(value) => {
                let value = value.trim().to_string();
                self.check_text(field, value, MAX_NAME_CHARS)
            }
            _ => {
                self.error(format!("{field}: must be a string or a whole number"));
                None
            }
        }
    }

    fn job(&mut self) -> Option<String> {
        if self.get("job").is_some_and(|value| !value.is_string()) {
            self.error("job: must be a string");
            return None;
        }
        let has_job = self.given("job");
        let has_script = self.given("script");
        let field = match (has_job, has_script) {
            (true, true) => {
                self.error("job: give job or script, not both");
                return None;
            }
            (false, true) => "script",
            _ => "job",
        };
        let job = self.text(field, MAX_NAME_CHARS);
        if job.is_none() && !self.has_error(field) {
            self.error("job: missing value. Give the name of the job");
        }
        job
    }

    fn event(&mut self) -> Option<Event> {
        if !self.given("event") {
            return Some(Event::Start);
        }
        let value = self.get("event")?;
        match value.as_str().map(str::trim) {
            Some("start") => Some(Event::Start),
            Some("success") => Some(Event::Success),
            Some("fail") => Some(Event::Fail),
            _ => {
                self.error("event: must be start, success or fail");
                None
            }
        }
    }

    /// A duration: a number of seconds, or a string for `parse_duration`.
    fn duration(&mut self, field: &str) -> Option<Duration> {
        match self.get(field)? {
            Value::Number(number) => match number.as_f64() {
                // Keep the fraction here. The range checks use the exact value,
                // then `whole_seconds` rounds up.
                Some(seconds) if seconds >= 0.0 && seconds.is_finite() => {
                    if seconds < 1e12 {
                        Some(Duration::from_secs_f64(seconds))
                    } else {
                        // Too large for any range: the range check reports it.
                        Some(Duration::MAX)
                    }
                }
                _ => {
                    self.error(format!("{field}: must be a number of seconds, 0 or more"));
                    None
                }
            },
            Value::String(text) if text.trim().is_empty() => None,
            Value::String(text) => match parse_duration(text) {
                Ok(duration) => Some(duration),
                Err(problem) => {
                    self.error(format!("{field}: {problem}"));
                    None
                }
            },
            _ => {
                self.error(format!(
                    "{field}: must be a number of seconds or a text such as 15m"
                ));
                None
            }
        }
    }

    fn tags(&mut self) -> Vec<String> {
        let Some(value) = self.get("tags") else {
            return Vec::new();
        };
        let Some(items) = value.as_array() else {
            self.error("tags: must be a list of strings");
            return Vec::new();
        };
        let mut tags = Vec::new();
        for item in items {
            let Some(tag) = item.as_str().map(str::trim) else {
                self.error("tags: must be a list of strings");
                return Vec::new();
            };
            if tag.is_empty() || tag.chars().count() > MAX_TAG_CHARS {
                self.error(format!(
                    "tags: each tag must be 1 to {MAX_TAG_CHARS} characters"
                ));
                return Vec::new();
            }
            if tag.chars().any(char::is_control) {
                self.error("tags: must not contain control characters");
                return Vec::new();
            }
            if self.replaced && tag.contains(char::REPLACEMENT_CHARACTER) {
                self.error("tags: must be valid UTF-8 text");
                return Vec::new();
            }
            if !tags.iter().any(|t| t == tag) {
                if tags.len() == MAX_TAGS {
                    self.error(format!("tags: must be {MAX_TAGS} different tags or less"));
                    return Vec::new();
                }
                tags.push(tag.to_string());
            }
        }
        tags
    }

    /// The message, cut to `MAX_MESSAGE_CHARS` characters. Line breaks and
    /// tabs stay. Other control characters (such as NUL, which Postgres
    /// refuses, and the escape codes of terminals) are removed.
    fn message(&mut self) -> String {
        match self.get("message") {
            None => String::new(),
            Some(Value::String(text)) => text
                .replace("\r\n", "\n")
                .chars()
                .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
                .collect::<String>()
                .trim()
                .chars()
                .take(MAX_MESSAGE_CHARS)
                .collect::<String>()
                .trim_end()
                .to_string(),
            Some(_) => {
                self.error("message: must be a string");
                String::new()
            }
        }
    }

    fn exit_code(&mut self) -> Option<i32> {
        let value = self.get("exit_code")?;
        let whole = value.as_i64().or_else(|| {
            // Some clients write whole numbers as 2.0.
            value
                .as_f64()
                .filter(|n| n.fract() == 0.0 && n.abs() < 1e10)
                .map(|n| n as i64)
        });
        match whole.and_then(|n| i32::try_from(n).ok()) {
            Some(code) => Some(code),
            None => {
                self.error("exit_code: must be a whole number");
                None
            }
        }
    }

    /// The metadata object, with the unknown fields of the body added. A key
    /// in `metadata` wins over an unknown field with the same name.
    ///
    /// The `metadata` object must obey the limits, or the ping fails. An
    /// unknown field that breaks a limit (NUL character, total size) is
    /// dropped: unknown fields never fail a ping.
    fn metadata(&mut self) -> Option<Map<String, Value>> {
        let mut metadata = match self.get("metadata") {
            None => Map::new(),
            Some(Value::Object(object)) => object.clone(),
            Some(_) => {
                self.error("metadata: must be a JSON object");
                return None;
            }
        };
        if contains_nul(&Value::Object(metadata.clone())) {
            // Postgres jsonb refuses the NUL character.
            self.error("metadata: must not contain the character U+0000");
            return None;
        }
        if json_size(&metadata) > MAX_METADATA_BYTES {
            self.error("metadata: must be 4 KB or less as JSON");
            return None;
        }
        // Keep a running size, so that the work grows only with the body.
        let mut size = json_size(&metadata);
        for (key, value) in self.fields {
            if KNOWN_FIELDS.contains(&key.as_str())
                || value.is_null()
                || metadata.contains_key(key)
                || key.contains('\0')
                || contains_nul(value)
            {
                continue;
            }
            // The key, the colon, the value and the comma.
            let entry = json_text_size(&Value::String(key.clone())) + json_text_size(value) + 2;
            if size + entry > MAX_METADATA_BYTES {
                continue;
            }
            size += entry;
            metadata.insert(key.clone(), value.clone());
        }
        if metadata.is_empty() {
            return None;
        }
        Some(metadata)
    }
}

/// The size of a JSON object as compact text, in bytes. The metadata limit
/// uses this size.
pub fn json_size(object: &Map<String, Value>) -> usize {
    serde_json::to_vec(object).map_or(usize::MAX, |json| json.len())
}

/// The size of a JSON value as text, in bytes.
fn json_text_size(value: &Value) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |json| json.len())
}

/// True if a key or a string in `value` contains the NUL character.
fn contains_nul(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains('\0'),
        Value::Array(items) => items.iter().any(contains_nul),
        Value::Object(fields) => fields
            .iter()
            .any(|(key, value)| key.contains('\0') || contains_nul(value)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse(value: Value) -> Result<Ping, PingError> {
        parse_ping(value.to_string().as_bytes())
    }

    fn errors(value: Value) -> Vec<String> {
        parse(value).expect_err("the ping must fail").errors
    }

    /// A valid start with `extra` fields added.
    fn start_with(extra: Value) -> Value {
        let mut body = json!({"job": "nightly-backup", "expected_duration": "15m"});
        for (key, value) in extra.as_object().expect("object") {
            body[key] = value.clone();
        }
        body
    }

    #[test]
    fn durations() {
        let cases = [
            ("900", 900),
            ("0", 0),
            ("90s", 90),
            ("15m", 900),
            ("2h", 7_200),
            ("1h30m", 5_400),
            ("2d", 172_800),
            ("1d2h3m4s", 93_784),
            (" 15m ", 900),
        ];
        for (text, seconds) in cases {
            assert_eq!(
                parse_duration(text),
                Ok(Duration::from_secs(seconds)),
                "{text}"
            );
        }
    }

    #[test]
    fn bad_durations() {
        for text in [
            "",
            "m",
            "15x",
            "1h30",
            "30m1h",
            "1h1h",
            "-5m",
            "1.5h",
            "15 m",
            "99999999999999999999d",
        ] {
            assert_eq!(
                parse_duration(text),
                Err(format!(
                    "\"{}\" is not a duration such as 90s, 15m, 1h30m or 2d",
                    text.trim()
                )),
                "{text}"
            );
        }
    }

    #[test]
    fn minimal_start() {
        let ping =
            parse(json!({"job": "nightly-backup", "expected_duration": "15m"})).expect("valid");
        assert_eq!(
            ping,
            Ping {
                job: "nightly-backup".to_string(),
                event: Event::Start,
                run_id: None,
                expected: Some(Duration::from_secs(900)),
                grace: Duration::ZERO,
                host: String::new(),
                tags: Vec::new(),
                message: String::new(),
                exit_code: None,
                metadata: None,
            }
        );
    }

    #[test]
    fn all_fields() {
        let ping = parse(json!({
            "job": "  nightly-backup ",
            "expected_duration": 900,
            "event": "start",
            "run_id": "r-42",
            "grace": "2m",
            "host": "db-1",
            "tags": ["backup", "prod", "backup"],
            "message": "  all good  ",
            "exit_code": 0,
            "metadata": {"size_mb": 512},
        }))
        .expect("valid");
        assert_eq!(ping.job, "nightly-backup");
        assert_eq!(ping.run_id.as_deref(), Some("r-42"));
        assert_eq!(ping.expected, Some(Duration::from_secs(900)));
        assert_eq!(ping.grace, Duration::from_secs(120));
        assert_eq!(ping.host, "db-1");
        assert_eq!(ping.tags, vec!["backup", "prod"]);
        assert_eq!(ping.message, "all good");
        assert_eq!(ping.exit_code, Some(0));
        assert_eq!(
            ping.metadata,
            Some(json!({"size_mb": 512}).as_object().unwrap().clone())
        );
    }

    #[test]
    fn script_is_an_alias_of_job() {
        let ping = parse(json!({"script": "backup.sh", "expected_duration": 60})).expect("valid");
        assert_eq!(ping.job, "backup.sh");
    }

    #[test]
    fn success_and_fail_need_no_expected_duration() {
        let success = parse(json!({"job": "x", "event": "success", "run_id": 17})).expect("valid");
        assert_eq!(success.event, Event::Success);
        assert_eq!(success.run_id.as_deref(), Some("17"));
        assert_eq!(success.expected, None);
        let fail = parse(json!({"job": "x", "event": "fail", "exit_code": 2})).expect("valid");
        assert_eq!(fail.event, Event::Fail);
        assert_eq!(fail.exit_code, Some(2));
    }

    #[test]
    fn null_and_empty_values_count_as_not_given() {
        let ping = parse(start_with(json!({
            "run_id": "", "host": null, "grace": null, "tags": null, "message": null, "event": null
        })))
        .expect("valid");
        assert_eq!(ping.run_id, None);
        assert_eq!(ping.event, Event::Start);
        assert_eq!(ping.grace, Duration::ZERO);
    }

    #[test]
    fn unknown_fields_go_into_metadata() {
        let ping = parse(start_with(json!({
            "metadata": {"rows": 10, "region": "eu"},
            "region": "us",
            "attempt": 3
        })))
        .expect("valid");
        let metadata = ping.metadata.expect("metadata");
        assert_eq!(metadata["rows"], json!(10));
        assert_eq!(metadata["region"], json!("eu"));
        assert_eq!(metadata["attempt"], json!(3));
    }

    #[test]
    fn long_message_is_cut() {
        let long = "é".repeat(MAX_MESSAGE_CHARS + 50);
        let ping = parse(start_with(json!({"message": long}))).expect("valid");
        assert_eq!(ping.message.chars().count(), MAX_MESSAGE_CHARS);
    }

    #[test]
    fn message_cut_in_the_middle_of_a_character_is_valid() {
        // "ç" is 0xC3 0xA7 in UTF-8. The client cut it after the first byte.
        let body = b"{\"job\":\"x\",\"expected_duration\":60,\"message\":\"a\xc3\"}";
        let ping = parse_ping(body).expect("valid");
        assert_eq!(ping.message, "a\u{FFFD}");
    }

    #[test]
    fn line_breaks_stay_in_the_message() {
        let ping = parse(start_with(json!({"message": "line 1\nline 2"}))).expect("valid");
        assert_eq!(ping.message, "line 1\nline 2");
    }

    #[test]
    fn error_not_json() {
        let errors = parse_ping(b"job=x").expect_err("must fail").errors;
        assert_eq!(errors.len(), 1);
        assert!(
            errors[0].starts_with("the body is not valid JSON: "),
            "{errors:?}"
        );
    }

    #[test]
    fn error_not_an_object() {
        assert_eq!(
            errors(json!(["job"])),
            vec!["the body must be a JSON object"]
        );
    }

    #[test]
    fn error_missing_job() {
        assert_eq!(
            errors(json!({"expected_duration": 60})),
            vec!["job: missing value. Give the name of the job"]
        );
    }

    #[test]
    fn error_job_and_script() {
        assert_eq!(
            errors(json!({"job": "a", "script": "b", "expected_duration": 60})),
            vec!["job: give job or script, not both"]
        );
    }

    #[test]
    fn error_job_type() {
        assert_eq!(
            errors(json!({"job": 5, "expected_duration": 60})),
            vec!["job: must be a string"]
        );
    }

    #[test]
    fn error_job_too_long() {
        assert_eq!(
            errors(json!({"job": "x".repeat(101), "expected_duration": 60})),
            vec!["job: must be 100 characters or less"]
        );
    }

    #[test]
    fn error_job_control_character() {
        assert_eq!(
            errors(json!({"job": "a\tb", "expected_duration": 60})),
            vec!["job: must not contain control characters"]
        );
    }

    #[test]
    fn error_event() {
        assert_eq!(
            errors(start_with(json!({"event": "finish"}))),
            vec!["event: must be start, success or fail"]
        );
    }

    #[test]
    fn error_missing_expected_duration_on_start() {
        assert_eq!(
            errors(json!({"job": "x"})),
            vec!["expected_duration: missing value. A start needs the expected duration"]
        );
    }

    #[test]
    fn error_expected_duration_too_short() {
        assert_eq!(
            errors(json!({"job": "x", "expected_duration": 4})),
            vec!["expected_duration: must be from 5 seconds to 35 days"]
        );
    }

    #[test]
    fn error_expected_duration_too_long() {
        assert_eq!(
            errors(json!({"job": "x", "expected_duration": "36d"})),
            vec!["expected_duration: must be from 5 seconds to 35 days"]
        );
    }

    #[test]
    fn error_expected_duration_text() {
        assert_eq!(
            errors(json!({"job": "x", "expected_duration": "soon"})),
            vec!["expected_duration: \"soon\" is not a duration such as 90s, 15m, 1h30m or 2d"]
        );
    }

    #[test]
    fn error_expected_duration_negative() {
        assert_eq!(
            errors(json!({"job": "x", "expected_duration": -60})),
            vec!["expected_duration: must be a number of seconds, 0 or more"]
        );
    }

    #[test]
    fn error_expected_duration_type() {
        assert_eq!(
            errors(json!({"job": "x", "expected_duration": true})),
            vec!["expected_duration: must be a number of seconds or a text such as 15m"]
        );
    }

    #[test]
    fn error_grace_too_long() {
        assert_eq!(
            errors(start_with(json!({"grace": "36d"}))),
            vec!["grace: must be 35 days or less"]
        );
    }

    #[test]
    fn error_run_id_too_long() {
        assert_eq!(
            errors(start_with(json!({"run_id": "r".repeat(101)}))),
            vec!["run_id: must be 100 characters or less"]
        );
    }

    #[test]
    fn error_run_id_type() {
        assert_eq!(
            errors(start_with(json!({"run_id": ["a"]}))),
            vec!["run_id: must be a string or a whole number"]
        );
    }

    #[test]
    fn error_host_too_long() {
        assert_eq!(
            errors(start_with(json!({"host": "h".repeat(256)}))),
            vec!["host: must be 255 characters or less"]
        );
    }

    #[test]
    fn error_too_many_tags() {
        let tags: Vec<String> = (0..11).map(|i| format!("t{i}")).collect();
        assert_eq!(
            errors(start_with(json!({"tags": tags}))),
            vec!["tags: must be 10 different tags or less"]
        );
    }

    #[test]
    fn error_tags_type() {
        assert_eq!(
            errors(start_with(json!({"tags": "backup"}))),
            vec!["tags: must be a list of strings"]
        );
        assert_eq!(
            errors(start_with(json!({"tags": ["a", 1]}))),
            vec!["tags: must be a list of strings"]
        );
    }

    #[test]
    fn error_tag_length() {
        assert_eq!(
            errors(start_with(json!({"tags": [" "]}))),
            vec!["tags: each tag must be 1 to 50 characters"]
        );
        assert_eq!(
            errors(start_with(json!({"tags": ["t".repeat(51)]}))),
            vec!["tags: each tag must be 1 to 50 characters"]
        );
    }

    #[test]
    fn error_message_type() {
        assert_eq!(
            errors(start_with(json!({"message": 5}))),
            vec!["message: must be a string"]
        );
    }

    #[test]
    fn error_exit_code() {
        assert_eq!(
            errors(start_with(json!({"exit_code": "2"}))),
            vec!["exit_code: must be a whole number"]
        );
        assert_eq!(
            errors(start_with(json!({"exit_code": 1.5}))),
            vec!["exit_code: must be a whole number"]
        );
        let ping = parse(start_with(json!({"exit_code": 2.0}))).expect("valid");
        assert_eq!(ping.exit_code, Some(2));
        assert_eq!(
            errors(start_with(json!({"exit_code": 4_294_967_296_i64}))),
            vec!["exit_code: must be a whole number"]
        );
    }

    #[test]
    fn error_metadata_type() {
        assert_eq!(
            errors(start_with(json!({"metadata": [1, 2]}))),
            vec!["metadata: must be a JSON object"]
        );
    }

    #[test]
    fn error_metadata_too_large() {
        assert_eq!(
            errors(start_with(
                json!({"metadata": {"notes": "n".repeat(MAX_METADATA_BYTES)}})
            )),
            vec!["metadata: must be 4 KB or less as JSON"]
        );
    }

    #[test]
    fn unknown_fields_that_break_a_limit_are_dropped() {
        let ping = parse(json!({
            "job": "x",
            "event": "success",
            "small": 1,
            "log": "l".repeat(MAX_METADATA_BYTES),
            "bad": "a\u{0}"
        }))
        .expect("valid");
        let metadata = ping.metadata.expect("metadata");
        assert_eq!(metadata.len(), 1);
        assert_eq!(metadata["small"], json!(1));
    }

    #[test]
    fn success_and_fail_ignore_the_durations() {
        let ping = parse(json!({
            "job": "x", "event": "success", "run_id": "r1",
            "expected_duration": 0, "grace": "soon"
        }))
        .expect("valid");
        assert_eq!(ping.expected, None);
        assert_eq!(ping.grace, Duration::ZERO);
    }

    #[test]
    fn byte_order_mark_is_removed() {
        let body = "\u{FEFF}{\"job\":\"x\",\"expected_duration\":60}";
        assert!(parse_ping(body.as_bytes()).is_ok());
    }

    #[test]
    fn all_errors_are_reported_together() {
        assert_eq!(
            errors(json!({"event": "x", "exit_code": "y"})),
            vec![
                "job: missing value. Give the name of the job",
                "event: must be start, success or fail",
                "exit_code: must be a whole number"
            ]
        );
    }

    #[test]
    fn message_keeps_line_breaks_and_tabs_only() {
        let ping = parse(start_with(
            json!({"message": "a\u{0}b\u{1b}[2Jc\r\nd\te\u{7}"}),
        ))
        .expect("valid");
        assert_eq!(ping.message, "ab[2Jc\nd\te");
    }

    #[test]
    fn error_nul_in_metadata() {
        assert_eq!(
            errors(start_with(json!({"metadata": {"k": "a\u{0}"}}))),
            vec!["metadata: must not contain the character U+0000"]
        );
        assert_eq!(
            errors(start_with(json!({"metadata": {"extra": [{"k\u{0}": 1}]}}))),
            vec!["metadata: must not contain the character U+0000"]
        );
    }

    #[test]
    fn error_invalid_utf8_in_a_name() {
        let body = b"{\"job\":\"back\xffup\",\"expected_duration\":60}";
        assert_eq!(
            parse_ping(body).expect_err("must fail").errors,
            vec!["job: must be valid UTF-8 text"]
        );
    }

    #[test]
    fn fraction_below_the_minimum_is_refused() {
        assert_eq!(
            errors(json!({"job": "x", "expected_duration": 4.5})),
            vec!["expected_duration: must be from 5 seconds to 35 days"]
        );
    }

    #[test]
    fn fractions_round_up_to_whole_seconds() {
        let ping =
            parse(json!({"job": "x", "expected_duration": 5.2, "grace": 0.4})).expect("valid");
        assert_eq!(ping.expected, Some(Duration::from_secs(6)));
        assert_eq!(ping.grace, Duration::from_secs(1));
    }

    #[test]
    fn duplicate_tags_do_not_count_against_the_limit() {
        let mut tags = vec!["a"; 10];
        tags.push("b");
        let ping = parse(start_with(json!({"tags": tags}))).expect("valid");
        assert_eq!(ping.tags, vec!["a", "b"]);
    }

    #[test]
    fn error_run_id_type_names_numbers() {
        assert_eq!(
            errors(start_with(json!({"run_id": true}))),
            vec!["run_id: must be a string or a whole number"]
        );
    }

    #[test]
    fn error_run_id_float_or_too_large() {
        assert_eq!(
            errors(start_with(json!({"run_id": 17.0}))),
            vec!["run_id: must be a string or a whole number"]
        );
        let body = b"{\"job\":\"x\",\"expected_duration\":60,\"run_id\":123456789012345678901}";
        assert_eq!(
            parse_ping(body).expect_err("must fail").errors,
            vec!["run_id: must be a string or a whole number"]
        );
    }

    #[test]
    fn empty_job_and_a_script_is_valid() {
        let ping = parse(json!({"job": " ", "script": "backup.sh", "expected_duration": 60}))
            .expect("valid");
        assert_eq!(ping.job, "backup.sh");
    }

    #[test]
    fn replacement_character_that_the_client_sent_is_valid() {
        let ping = parse(json!({"job": "a\u{fffd}", "expected_duration": 60})).expect("valid");
        assert_eq!(ping.job, "a\u{fffd}");
    }

    #[test]
    fn unknown_fields_with_null_are_not_kept() {
        let ping = parse(start_with(json!({"foo": null}))).expect("valid");
        assert_eq!(ping.metadata, None);
    }

    #[test]
    fn bad_event_gives_only_the_event_error() {
        assert_eq!(
            errors(json!({"job": "x", "event": "succes"})),
            vec!["event: must be start, success or fail"]
        );
    }

    #[test]
    fn empty_values_count_as_not_given_for_event_and_durations() {
        let ping = parse(json!({"job": "x", "event": " ", "expected_duration": 60, "grace": ""}))
            .expect("valid");
        assert_eq!(ping.event, Event::Start);
        assert_eq!(ping.grace, Duration::ZERO);
        assert_eq!(
            errors(json!({"job": "x", "expected_duration": ""})),
            vec!["expected_duration: missing value. A start needs the expected duration"]
        );
    }

    #[test]
    fn error_job_type_with_a_script() {
        assert_eq!(
            errors(json!({"job": 5, "script": "x", "expected_duration": 60})),
            vec!["job: must be a string"]
        );
    }

    #[test]
    fn duration_error_cuts_and_escapes_the_text() {
        let text = format!("\u{1b}[2J{}", "x".repeat(100));
        let message = parse_duration(&text).expect_err("must fail");
        assert!(message.starts_with("\"\\u{1b}[2Jxxx"), "{message}");
        assert!(message.contains("…\" is not a duration"), "{message}");
        assert!(!message.contains('\u{1b}'));
    }

    #[test]
    fn very_large_durations_give_the_range_message() {
        assert_eq!(
            errors(json!({"job": "x", "expected_duration": 1e13})),
            vec!["expected_duration: must be from 5 seconds to 35 days"]
        );
        assert_eq!(
            errors(start_with(json!({"grace": 1e13}))),
            vec!["grace: must be 35 days or less"]
        );
    }

    #[test]
    fn cut_message_does_not_end_in_a_line_break() {
        let text = format!("{}\n\nmore text", "a".repeat(MAX_MESSAGE_CHARS - 1));
        let ping = parse(start_with(json!({"message": text}))).expect("valid");
        assert_eq!(ping.message, "a".repeat(MAX_MESSAGE_CHARS - 1));
    }

    #[test]
    fn error_tag_control_character() {
        assert_eq!(
            errors(start_with(json!({"tags": ["a\tb"]}))),
            vec!["tags: must not contain control characters"]
        );
    }

    #[test]
    fn error_invalid_utf8_in_a_tag() {
        let body = b"{\"job\":\"x\",\"expected_duration\":60,\"tags\":[\"a\xff\"]}";
        assert_eq!(
            parse_ping(body).expect_err("must fail").errors,
            vec!["tags: must be valid UTF-8 text"]
        );
    }

    #[test]
    fn error_script_type() {
        assert_eq!(
            errors(json!({"script": 5, "expected_duration": 60})),
            vec!["script: must be a string"]
        );
    }

    #[test]
    fn error_host_type_and_control_character() {
        assert_eq!(
            errors(start_with(json!({"host": 5}))),
            vec!["host: must be a string"]
        );
        assert_eq!(
            errors(start_with(json!({"host": "a\u{7}"}))),
            vec!["host: must not contain control characters"]
        );
    }

    #[test]
    fn error_run_id_control_character_and_invalid_utf8() {
        assert_eq!(
            errors(start_with(json!({"run_id": "a\nb"}))),
            vec!["run_id: must not contain control characters"]
        );
        let body = b"{\"job\":\"x\",\"expected_duration\":60,\"run_id\":\"r\xfe\"}";
        assert_eq!(
            parse_ping(body).expect_err("must fail").errors,
            vec!["run_id: must be valid UTF-8 text"]
        );
    }

    #[test]
    fn error_run_id_with_the_engine_prefix() {
        assert_eq!(
            errors(start_with(json!({"run_id": "auto-500"}))),
            vec!["run_id: names that start with auto- are kept for the engine"]
        );
    }

    #[test]
    fn success_and_fail_can_use_an_engine_run_name() {
        let ping =
            parse(json!({"job": "x", "event": "success", "run_id": "auto-7"})).expect("valid");
        assert_eq!(ping.run_id.as_deref(), Some("auto-7"));
    }
}
