use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use super::{
    lock,
    policy::{Level, LogPolicy},
    queue::{EnqueueOutcome, Entry, Queue, QueueLimits, MAX_ENTRY_BYTES, MAX_MESSAGE_CHARS},
    redaction::redact,
    writer::{
        append_log_line, format_entry, prepare_directory, LOG_FILE_NAME, ROTATED_LOG_FILE_NAME,
    },
    Logger,
};

fn temp_root(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let unique = NEXT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "wuwa-logging-test-{}-{}-{}",
        std::process::id(),
        label,
        unique
    ))
}

struct TempDir {
    root: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let root = temp_root(label);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn log_dir(&self) -> PathBuf {
        self.root.join("logs")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn entry(level: Level, message: &str) -> Entry {
    Entry {
        seq: 0,
        timestamp_ms: 1,
        level,
        message: message.to_string(),
    }
}

// ---- redaction tests moved from system.rs (original assertions kept) ----

#[test]
fn redaction_covers_camel_case_credentials_and_websocket_queries() {
    let safe = redact(
        "accessToken=abc-123 refreshToken: def-456 Cookie: kuro_infoToken=ghi-789 \
         wss://host/socket.io/?token=jkl-012&roomNo=42",
    );
    for secret in ["abc-123", "def-456", "ghi-789", "jkl-012"] {
        assert!(!safe.contains(secret), "{secret} leaked: {safe}");
    }
    assert!(safe.contains("[REDACTED]"));
}

#[test]
fn redaction_keeps_url_paths_and_benign_words() {
    let safe = redact("GET https://example.com/path?secret=1 tokenization is fine");
    assert!(safe.contains("https://example.com/path"));
    assert!(safe.contains("[REDACTED]"));
    assert!(!safe.contains("secret=1"));
    assert!(safe.contains("tokenization is fine"));
}

#[test]
fn redaction_escapes_line_breaks() {
    assert_eq!(redact("a\nb"), "a\\nb");
}

#[test]
fn redaction_escapes_other_control_characters() {
    let safe = redact("a\r\n\u{1b}[31m\u{0}\tb");
    assert_eq!(safe, "a\\r\\n\\u{1b}[31m\\u{0}\\tb");
    assert!(!safe.contains('\u{1b}'));
    assert!(!safe.contains('\u{0}'));
    assert!(!safe.contains('\r'));
    assert!(!safe.contains('\n'));
}

#[test]
fn redaction_covers_multi_value_and_quoted_cookies() {
    let cases = [
        ("Cookie: a=FAKE_A; sid=FAKE_B", &["FAKE_A", "FAKE_B"][..]),
        (
            "Set-Cookie: session=FAKE_C; Path=/; HttpOnly; Secure",
            &["FAKE_C"][..],
        ),
        (
            "cookie:\t first = \"FAKE_D; value\" ;  second='FAKE_E'",
            &["FAKE_D", "FAKE_E"][..],
        ),
        (
            "\"cookie\": \"a=FAKE_F; sid=FAKE_G\", \"safe\": \"visible\"",
            &["FAKE_F", "FAKE_G"][..],
        ),
        ("Cookie: \"FAKE_H\"; sid=FAKE_I", &["FAKE_H", "FAKE_I"][..]),
    ];
    for (input, secrets) in cases {
        let safe = redact(input);
        for secret in secrets {
            assert!(!safe.contains(secret), "{secret} leaked: {safe}");
        }
        assert!(safe.contains("[REDACTED]"), "{safe}");
    }
    assert_eq!(
        redact("Cookie: a=FAKE_A; sid=FAKE_B next=visible"),
        "Cookie: [REDACTED] next=visible"
    );
    assert_eq!(
        redact("\"cookie\": \"a=FAKE_F; sid=FAKE_G\", \"safe\": \"visible\""),
        "\"cookie\": \"[REDACTED]\", \"safe\": \"visible\""
    );
}

#[test]
fn redaction_covers_authorization_schemes() {
    let cases = [
        ("Authorization: Basic FAKE_BASIC", &["FAKE_BASIC"][..]),
        (
            "authorization: Bearer FAKE_BEARER",
            &["FAKE_BEARER"][..],
        ),
        (
            "Authorization: Digest username=\"FAKE_USER\", realm=\"FAKE_REALM\", response=\"FAKE_RESP\"",
            &["FAKE_USER", "FAKE_REALM", "FAKE_RESP"][..],
        ),
        (
            "Proxy-Authorization: Token FAKE_TOKEN",
            &["FAKE_TOKEN"][..],
        ),
        (
            "Authorization: Negotiate FAKE_NEG==",
            &["FAKE_NEG"][..],
        ),
        (
            "\"authorization\":\"Basic FAKE_JSON\",\"safe\":\"visible\"",
            &["FAKE_JSON"][..],
        ),
    ];
    for (input, secrets) in cases {
        let safe = redact(input);
        for secret in secrets {
            assert!(!safe.contains(secret), "{secret} leaked: {safe}");
        }
        assert!(safe.contains("[REDACTED]"), "{safe}");
    }
    assert_eq!(
        redact("Authorization: Basic   FAKE_SPACE next=visible"),
        "Authorization: [REDACTED] next=visible"
    );
    assert_eq!(
        redact("\"authorization\":\"Basic FAKE_JSON\",\"safe\":\"visible\""),
        "\"authorization\":\"[REDACTED]\",\"safe\":\"visible\""
    );
}

#[test]
fn redaction_covers_url_userinfo() {
    let safe = redact(
        "GET https://user:FAKE_PASS@example.com/path?token=FAKE_Q \
         https://FAKE_USER@example.com wss://FAKE_WS@host/socket",
    );
    for secret in ["user:FAKE_PASS", "FAKE_Q", "FAKE_USER", "FAKE_WS"] {
        assert!(!safe.contains(secret), "{secret} leaked: {safe}");
    }
    assert!(safe.contains("https://[REDACTED]@example.com/path"));
    assert!(safe.contains("https://[REDACTED]@example.com "));
    assert!(safe.contains("wss://[REDACTED]@host/socket"));
    assert_eq!(
        redact("See \"https://user:FAKE@example.com/path\""),
        "See \"https://[REDACTED]@example.com/path\""
    );
    assert_eq!(
        redact("https://user:p@ss@example.com/path"),
        "https://[REDACTED]@example.com/path"
    );
}

// ---- format, length, permissions, rotation ----

#[test]
fn logger_formats_timestamp_level_and_escapes_newlines() {
    let temp = TempDir::new("format");
    let logger = Logger::start(temp.log_dir(), LogPolicy::default_for_build(false)).unwrap();
    logger.log(Level::Info, "hello\nworld").unwrap();
    logger.log(Level::Error, "second").unwrap();
    logger.flush().unwrap();
    let text = fs::read_to_string(temp.log_dir().join(LOG_FILE_NAME)).unwrap();
    assert_eq!(text.matches('\n').count(), 2, "{text}");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    for (line, expected_level) in lines.iter().zip(["info", "error"]) {
        let (timestamp, rest) = line.split_once(' ').unwrap();
        assert!(timestamp.parse::<u128>().is_ok(), "{line}");
        let (level, message) = rest.split_once(' ').unwrap();
        assert_eq!(level, expected_level);
        assert!(!message.is_empty());
    }
    assert!(lines[0].ends_with(" info hello\\nworld"));
}

#[test]
fn oversized_messages_keep_priority_but_never_log_a_raw_prefix() {
    let temp = TempDir::new("oversized");
    let logger = Logger::start(temp.log_dir(), LogPolicy::default_for_build(false)).unwrap();
    let exact = "😀".repeat(MAX_MESSAGE_CHARS);
    assert_eq!(exact.len(), MAX_ENTRY_BYTES);
    logger.log(Level::Info, &exact).unwrap();
    let oversized = format!("https://FAKE:{}@example.org", exact);
    logger.log(Level::Error, &oversized).unwrap();
    logger.flush().unwrap();
    let text = fs::read_to_string(temp.log_dir().join(LOG_FILE_NAME)).unwrap();
    assert!(text.contains(&exact));
    assert!(text.ends_with(" error [oversized log message omitted]\n"));
    assert!(!text.contains("FAKE"));
}

#[test]
fn logger_truncates_messages_to_the_character_limit() {
    let message = "a".repeat(MAX_MESSAGE_CHARS + 128);
    let line = format_entry(&entry(Level::Info, &message));
    let body = line
        .split_once(' ')
        .and_then(|(_, rest)| rest.split_once(' '))
        .map(|(_, message)| message)
        .unwrap();
    let body = body.strip_suffix('\n').unwrap();
    assert_eq!(body.chars().count(), MAX_MESSAGE_CHARS);
    assert_eq!(line.matches('\n').count(), 1);
}

#[cfg(unix)]
#[test]
fn log_directory_and_files_use_private_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new("permissions");
    let logs = temp.log_dir();
    fs::create_dir_all(&logs).unwrap();
    fs::set_permissions(&logs, fs::Permissions::from_mode(0o755)).unwrap();
    let existing = logs.join(LOG_FILE_NAME);
    fs::write(&existing, "old\n").unwrap();
    fs::set_permissions(&existing, fs::Permissions::from_mode(0o644)).unwrap();

    let logger = Logger::start(logs.clone(), LogPolicy::default_for_build(false)).unwrap();
    // Initialization already tightened an existing directory and log file,
    // before any entry was written.
    assert_eq!(
        fs::metadata(&logs).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&existing).unwrap().permissions().mode() & 0o777,
        0o600
    );

    logger.log(Level::Info, "hello").unwrap();
    logger.flush().unwrap();
    assert_eq!(
        fs::metadata(logs.join(LOG_FILE_NAME))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn rotation_moves_current_file_to_app_log_1_at_the_size_limit() {
    let temp = TempDir::new("rotation");
    let logs = temp.log_dir();
    fs::create_dir_all(&logs).unwrap();
    prepare_directory(&logs).unwrap();

    let max_bytes = 20;
    append_log_line(&logs, "111 info first\n", max_bytes).unwrap();
    // 16 + 17 > 20: rotate before appending the second line.
    append_log_line(&logs, "222 info second\n", max_bytes).unwrap();
    assert_eq!(
        fs::read_to_string(logs.join(ROTATED_LOG_FILE_NAME)).unwrap(),
        "111 info first\n"
    );
    assert_eq!(
        fs::read_to_string(logs.join(LOG_FILE_NAME)).unwrap(),
        "222 info second\n"
    );

    // Fits in the current file (17 + 16 = 33 > 20 actually rotates again):
    // add a short line that fits, then verify a subsequent overflow rotates
    // the whole accumulated current file and replaces app.log.1.
    append_log_line(&logs, "3\n", max_bytes).unwrap();
    assert_eq!(
        fs::read_to_string(logs.join(LOG_FILE_NAME)).unwrap(),
        "222 info second\n3\n"
    );
    append_log_line(&logs, "4 info fourth\n", max_bytes).unwrap();
    assert_eq!(
        fs::read_to_string(logs.join(ROTATED_LOG_FILE_NAME)).unwrap(),
        "222 info second\n3\n"
    );
    assert_eq!(
        fs::read_to_string(logs.join(LOG_FILE_NAME)).unwrap(),
        "4 info fourth\n"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in [LOG_FILE_NAME, ROTATED_LOG_FILE_NAME] {
            assert_eq!(
                fs::metadata(logs.join(name)).unwrap().permissions().mode() & 0o777,
                0o600,
                "{name}"
            );
        }
    }
}

// ---- queue policy and backpressure ----

#[test]
fn queue_full_drops_low_priority_and_keeps_high_priority() {
    let limits = QueueLimits {
        capacity: 8,
        reserve: 2,
    };
    let queue = Queue::new(limits);
    // Low-priority entries stop at capacity - reserve = 6.
    for index in 0..6 {
        assert_eq!(
            queue.push(entry(Level::Info, &format!("low-{index}"))),
            EnqueueOutcome::Queued
        );
    }
    assert_eq!(
        queue.push(entry(Level::Debug, "low-overflow")),
        EnqueueOutcome::DroppedLowPriority
    );
    let state = lock(&queue.state);
    assert_eq!(state.entries.len(), 6);
    assert_eq!(state.low_count, 6);
    assert_eq!(state.dropped_low_priority, 1);
    drop(state);

    // The reserved two slots accept warn/error even after the low flood.
    assert_eq!(
        queue.push(entry(Level::Warn, "warn-1")),
        EnqueueOutcome::Queued
    );
    assert_eq!(
        queue.push(entry(Level::Error, "error-1")),
        EnqueueOutcome::Queued
    );
    assert_eq!(lock(&queue.state).entries.len(), 8);

    // A full queue keeps the high-priority entry by evicting the oldest low
    // priority one instead of dropping the warning.
    assert_eq!(
        queue.push(entry(Level::Warn, "warn-2")),
        EnqueueOutcome::Queued
    );
    let state = lock(&queue.state);
    assert_eq!(state.entries.len(), 8);
    assert_eq!(state.high_count, 3);
    assert_eq!(state.low_count, 5);
    assert!(state
        .entries
        .iter()
        .any(|queued| queued.message == "warn-2"));
    assert!(!state.entries.iter().any(|queued| queued.message == "low-0"));
    assert_eq!(state.dropped_low_priority, 2);
    assert_eq!(state.dropped_high_priority, 0);
}

#[test]
fn all_high_priority_full_queue_reports_instead_of_silent_loss() {
    let queue = Queue::new(QueueLimits {
        capacity: 2,
        reserve: 1,
    });
    assert_eq!(
        queue.push(entry(Level::Warn, "warn-1")),
        EnqueueOutcome::Queued
    );
    assert_eq!(
        queue.push(entry(Level::Error, "error-1")),
        EnqueueOutcome::Queued
    );
    assert_eq!(
        queue.push(entry(Level::Error, "error-2")),
        EnqueueOutcome::DroppedHighPriority
    );
    let state = lock(&queue.state);
    assert_eq!(state.dropped_high_priority, 1);
    assert_eq!(state.entries.len(), 2);
}

#[test]
fn logger_backpressure_drops_low_priority_and_reports_high_priority_loss() {
    let temp = TempDir::new("backpressure");
    let logger = Logger::start_with_limits(
        temp.log_dir(),
        LogPolicy::default_for_build(true),
        QueueLimits {
            capacity: 4,
            reserve: 1,
        },
    )
    .unwrap();
    logger.pause_worker();

    // low_limit = 3
    for index in 0..3 {
        logger.log(Level::Info, &format!("low-{index}")).unwrap();
    }
    logger.log(Level::Info, "low-dropped").unwrap();
    assert_eq!(logger.stats().dropped_low_priority, 1);

    // Reserved slot plus eviction of the oldest low entry keep warnings.
    logger.log(Level::Warn, "warn-1").unwrap();
    logger.log(Level::Error, "error-1").unwrap();
    logger.log(Level::Warn, "warn-2").unwrap();
    let stats = logger.stats();
    assert_eq!(stats.pending, 4);
    assert_eq!(stats.dropped_low_priority, 3);
    assert_eq!(stats.dropped_high_priority, 0);

    // One low-priority entry is still queued; this evicts it, so the whole
    // queue is now high priority.
    logger.log(Level::Warn, "warn-3").unwrap();
    assert_eq!(logger.stats().dropped_low_priority, 4);

    // All four slots are now high priority; the next high-priority message
    // is not silently dropped: the call reports it and stats count it.
    assert!(logger.log(Level::Error, "error-dropped").is_err());
    assert_eq!(logger.stats().dropped_high_priority, 1);

    logger.resume_worker();
    logger.flush().unwrap();
    let text = fs::read_to_string(temp.log_dir().join(LOG_FILE_NAME)).unwrap();
    let messages: Vec<&str> = text
        .lines()
        .map(|line| line.split_once(' ').unwrap().1)
        .map(|rest| rest.split_once(' ').unwrap().1)
        .collect();
    assert_eq!(messages, ["warn-1", "error-1", "warn-2", "warn-3"]);
}

// ---- ordering, flush, shutdown, policy ----

#[test]
fn background_writer_preserves_fifo_order() {
    let temp = TempDir::new("order");
    let logger = Logger::start(temp.log_dir(), LogPolicy::default_for_build(true)).unwrap();
    let levels = [
        Level::Debug,
        Level::Info,
        Level::Warn,
        Level::Error,
        Level::Trace,
    ];
    for index in 0..64 {
        logger
            .log(levels[index % levels.len()], &format!("entry-{index:03}"))
            .unwrap();
    }
    logger.flush().unwrap();
    let text = fs::read_to_string(temp.log_dir().join(LOG_FILE_NAME)).unwrap();
    let messages: Vec<&str> = text
        .lines()
        .map(|line| line.split_once(' ').unwrap().1)
        .map(|rest| rest.split_once(' ').unwrap().1)
        .collect();
    let expected: Vec<String> = (0..64).map(|index| format!("entry-{index:03}")).collect();
    assert_eq!(
        messages,
        expected.iter().map(String::as_str).collect::<Vec<_>>()
    );
}

#[test]
fn flush_waits_until_paused_writer_has_written_everything() {
    let temp = TempDir::new("flush");
    let logger = Logger::start(temp.log_dir(), LogPolicy::default_for_build(false)).unwrap();
    logger.pause_worker();
    logger.log(Level::Warn, "flushed-1").unwrap();
    logger.log(Level::Error, "flushed-2").unwrap();
    // While paused the writer cannot consume entries; resuming and flushing
    // must deterministically produce both lines.
    logger.resume_worker();
    logger.flush().unwrap();
    let text = fs::read_to_string(temp.log_dir().join(LOG_FILE_NAME)).unwrap();
    let messages: Vec<&str> = text
        .lines()
        .map(|line| line.split_once(' ').unwrap().1)
        .map(|rest| rest.split_once(' ').unwrap().1)
        .collect();
    assert_eq!(messages, ["flushed-1", "flushed-2"]);
}

#[test]
fn shutdown_drains_every_enqueued_high_priority_entry() {
    let temp = TempDir::new("shutdown");
    let logger = Logger::start(temp.log_dir(), LogPolicy::default_for_build(false)).unwrap();
    logger.pause_worker();
    for index in 0..10 {
        logger
            .log(Level::Error, &format!("shutdown-{index}"))
            .unwrap();
    }
    // Shutdown ignores the test pause, drains, and joins the writer.
    logger.shutdown();
    let text = fs::read_to_string(temp.log_dir().join(LOG_FILE_NAME)).unwrap();
    let messages: Vec<&str> = text
        .lines()
        .map(|line| line.split_once(' ').unwrap().1)
        .map(|rest| rest.split_once(' ').unwrap().1)
        .collect();
    let expected: Vec<String> = (0..10).map(|index| format!("shutdown-{index}")).collect();
    assert_eq!(
        messages,
        expected.iter().map(String::as_str).collect::<Vec<_>>()
    );
    // Shutdown is idempotent and later enqueues fail instead of losing data.
    logger.shutdown();
    assert!(logger.log(Level::Error, "after-shutdown").is_err());
}

#[test]
fn release_debug_policy_filters_without_enqueuing_or_formatting() {
    // Default policy: release builds disable debug/trace, info stays on;
    // debug builds enable debug/trace.
    let release = LogPolicy::default_for_build(false);
    assert!(!release.debug_enabled());
    assert!(release.info_enabled());
    let debug_build = LogPolicy::default_for_build(true);
    assert!(debug_build.debug_enabled());

    let temp = TempDir::new("policy");
    let logger = Logger::start(temp.log_dir(), release.clone()).unwrap();
    logger.log(Level::Debug, "debug-filtered").unwrap();
    logger.log(Level::Trace, "trace-filtered").unwrap();
    logger.log(Level::Info, "info-kept").unwrap();
    logger.flush().unwrap();
    let stats = logger.stats();
    assert_eq!(stats.queued, 1);
    assert_eq!(stats.filtered, 2);
    let text = fs::read_to_string(temp.log_dir().join(LOG_FILE_NAME)).unwrap();
    assert!(text.contains("info-kept"));
    assert!(!text.contains("debug-filtered"));
    assert!(!text.contains("trace-filtered"));

    // Runtime toggle: debug can be enabled, then info disabled while
    // warn/error remain available.
    release.set_debug_enabled(true);
    release.set_info_enabled(false);
    assert!(release.debug_enabled());
    assert!(!release.info_enabled());
    logger.log(Level::Debug, "debug-now-kept").unwrap();
    logger.log(Level::Info, "info-now-filtered").unwrap();
    logger.log(Level::Warn, "warn-kept").unwrap();
    logger.flush().unwrap();
    let text = fs::read_to_string(temp.log_dir().join(LOG_FILE_NAME)).unwrap();
    assert!(text.contains("debug-now-kept"));
    assert!(!text.contains("info-now-filtered"));
    assert!(text.contains("warn-kept"));
    assert!(release.allows(Level::Error));
}

#[test]
fn unsupported_log_level_is_rejected_before_enqueue() {
    assert_eq!(Level::parse("verbose"), None);
    assert_eq!(Level::parse("info"), Some(Level::Info));
    assert_eq!(Level::parse("ERROR"), None);
}

#[test]
fn login_callback_and_detached_fields_never_reach_disk() {
    for text in [
        "WUWA-buddy://auth/callback?state=private&code=private",
        "code=private state=private cuid=private user_id=private puid=private",
        "overseas-oauth-done-private",
    ] {
        assert!(!redact(text).contains("private"));
    }
}
