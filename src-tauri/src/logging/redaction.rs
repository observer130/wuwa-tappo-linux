//! Secret redaction and control-character escaping for log messages.

fn is_secret_separator(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'=' | b':' | b'"' | b'\'')
}

fn is_value_terminator(byte: u8) -> bool {
    byte.is_ascii_whitespace()
        || matches!(
            byte,
            b'"' | b'\'' | b'&' | b';' | b',' | b'}' | b'>' | b'\\'
        )
}

fn is_url_userinfo_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'.'
                | b'_'
                | b'~'
                | b'%'
                | b'!'
                | b'$'
                | b'&'
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
                | b'='
                | b':'
        )
}

fn scan_quoted(bytes: &[u8], start: usize) -> (usize, bool) {
    let quote = bytes[start];
    let mut index = start + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' if index + 1 < bytes.len() => index += 2,
            byte if byte == quote => return (index + 1, true),
            b'\r' | b'\n' => return (index, false),
            _ => index += 1,
        }
    }
    (bytes.len(), false)
}

fn quoted_header_value_range(bytes: &[u8], value_start: usize) -> Option<(usize, usize)> {
    let quote = *bytes.get(value_start)?;
    if !matches!(quote, b'"' | b'\'') {
        return None;
    }
    let (after_quote, closed) = scan_quoted(bytes, value_start);
    if !closed {
        return Some((value_start + 1, after_quote));
    }
    let mut probe = after_quote;
    while matches!(bytes.get(probe), Some(b' ' | b'\t')) {
        probe += 1;
    }
    if matches!(bytes.get(probe), Some(b';' | b'=')) {
        return None;
    }
    Some((value_start + 1, after_quote - 1))
}

fn header_value_start(bytes: &[u8], key_end: usize) -> Option<usize> {
    let mut index = key_end;
    while matches!(bytes.get(index), Some(b' ' | b'\t' | b'"' | b'\'')) {
        index += 1;
    }
    if !matches!(bytes.get(index), Some(b':' | b'=')) {
        return None;
    }
    index += 1;
    while matches!(bytes.get(index), Some(b' ' | b'\t')) {
        index += 1;
    }
    Some(index)
}

fn scan_cookie_header_value(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    let mut last_content = start;
    let mut separator_before = true;
    while index < bytes.len() {
        match bytes[index] {
            b'\r' | b'\n' | b',' | b'}' | b']' | b'>' => break,
            b';' | b'=' => {
                index += 1;
                last_content = index;
                separator_before = true;
            }
            b'"' | b'\'' if separator_before => {
                let (next, closed) = scan_quoted(bytes, index);
                if closed {
                    index = next;
                    last_content = index;
                    separator_before = false;
                } else {
                    last_content = next;
                    break;
                }
            }
            b'"' | b'\'' => break,
            b' ' | b'\t' => {
                let mut probe = index;
                while matches!(bytes.get(probe), Some(b' ' | b'\t')) {
                    probe += 1;
                }
                let continues = separator_before || matches!(bytes.get(probe), Some(b';' | b'='));
                if probe >= bytes.len() || !continues {
                    break;
                }
                index = probe;
            }
            _ => {
                index += 1;
                last_content = index;
                separator_before = false;
            }
        }
    }
    last_content
}

fn scan_authorization_header_value(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    let mut last_content = start;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
            index += 1;
            last_content = index;
        } else {
            break;
        }
    }
    let mut allow_space = true;
    while index < bytes.len() {
        match bytes[index] {
            b'\r' | b'\n' | b'}' | b']' | b'>' => break,
            b',' | b';' | b'=' => {
                index += 1;
                last_content = index;
                allow_space = true;
            }
            b'"' | b'\'' => {
                let (next, closed) = scan_quoted(bytes, index);
                if closed {
                    index = next;
                    last_content = index;
                    allow_space = false;
                } else {
                    last_content = next;
                    break;
                }
            }
            b' ' | b'\t' => {
                let mut probe = index;
                while matches!(bytes.get(probe), Some(b' ' | b'\t')) {
                    probe += 1;
                }
                let continues = allow_space || matches!(bytes.get(probe), Some(b',' | b';' | b'='));
                if probe >= bytes.len() || !continues {
                    break;
                }
                index = probe;
            }
            _ => {
                index += 1;
                last_content = index;
                allow_space = false;
            }
        }
    }
    last_content
}

pub(super) fn redact(message: &str) -> String {
    let lower = message.to_ascii_lowercase();
    if lower.contains("wuwa-buddy:") || lower.contains("overseas-oauth-") {
        return "[login details omitted]".into();
    }
    let bytes = message.as_bytes();
    let mut ranges = Vec::new();
    for scheme in ["https://", "http://", "wss://", "ws://"] {
        let mut from = 0;
        while let Some(offset) = lower[from..].find(scheme) {
            let start = from + offset;
            let authority_start = start + scheme.len();
            let mut probe = authority_start;
            let mut last_at = None;
            while probe < bytes.len() {
                let byte = bytes[probe];
                if byte == b'@' {
                    last_at = Some(probe);
                } else if !is_url_userinfo_byte(byte) {
                    break;
                }
                probe += 1;
            }
            if let Some(at) = last_at {
                if at > authority_start {
                    ranges.push((authority_start, at));
                }
            }
            let end = bytes[start..]
                .iter()
                .position(|byte| is_value_terminator(*byte) && *byte != b'&')
                .map_or(bytes.len(), |offset| start + offset);
            if let Some(offset) = bytes[start..end]
                .iter()
                .position(|b| matches!(b, b'?' | b'#'))
            {
                ranges.push((start + offset, end));
            }
            from = end.max(start + scheme.len());
        }
    }
    for key in ["cookie", "set-cookie", "authorization"] {
        let mut from = 0;
        while let Some(offset) = lower[from..].find(key) {
            let start = from + offset;
            let key_end = start + key.len();
            from = key_end;
            if start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
                continue;
            }
            if key_end < bytes.len()
                && (bytes[key_end].is_ascii_alphanumeric() || bytes[key_end] == b'_')
            {
                continue;
            }
            let Some(value_start) = header_value_start(bytes, key_end) else {
                continue;
            };
            if value_start >= bytes.len() {
                continue;
            }
            if let Some((redact_start, redact_end)) = quoted_header_value_range(bytes, value_start)
            {
                if redact_end > redact_start {
                    ranges.push((redact_start, redact_end));
                }
                continue;
            }
            let end = if key == "authorization" {
                scan_authorization_header_value(bytes, value_start)
            } else {
                scan_cookie_header_value(bytes, value_start)
            };
            if end > value_start {
                ranges.push((value_start, end));
            }
        }
    }
    for key in [
        "state",
        "code",
        "cuid",
        "puid",
        "userid",
        "user_id",
        "uid",
        "access_token",
        "accesstoken",
        "refresh_token",
        "refreshtoken",
        "kuro_infotoken",
        "infotoken",
        "authorization",
        "cookie",
        "set-cookie",
        "password",
        "passwd",
        "token",
    ] {
        let mut from = 0;
        while let Some(offset) = lower[from..].find(key) {
            let start = from + offset;
            let key_end = start + key.len();
            from = key_end;
            if start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
                continue;
            }
            if key_end < bytes.len()
                && (bytes[key_end].is_ascii_alphanumeric() || bytes[key_end] == b'_')
            {
                continue;
            }
            let mut value_start = key_end;
            let mut separator_seen = false;
            while value_start < bytes.len() && is_secret_separator(bytes[value_start]) {
                separator_seen |= matches!(bytes[value_start], b'=' | b':');
                value_start += 1;
            }
            if !separator_seen {
                continue;
            }
            let value_end = bytes[value_start..]
                .iter()
                .position(|byte| is_value_terminator(*byte))
                .map_or(bytes.len(), |offset| value_start + offset);
            if value_end > value_start {
                ranges.push((value_start, value_end));
            }
        }
    }
    let mut from = 0;
    while let Some(offset) = lower[from..].find("bearer ") {
        let start = from + offset + "bearer ".len();
        let end = bytes[start..]
            .iter()
            .position(|byte| is_value_terminator(*byte))
            .map_or(bytes.len(), |offset| start + offset);
        if end > start {
            ranges.push((start, end));
        }
        from = end.max(start);
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        merged.push((start, end));
    }
    let mut safe = String::with_capacity(message.len());
    let mut cursor = 0;
    for (start, end) in merged {
        safe.push_str(&message[cursor..start]);
        safe.push_str("[REDACTED]");
        cursor = end;
    }
    safe.push_str(&message[cursor..]);
    escape_control_chars(&safe)
}

/// Escape CR/LF and every other control character so one message always stays
/// on one log line and cannot inject terminal escapes or NUL bytes. Standard
/// escapes (`\r`, `\n`, `\t`, `\u{..}`) match the wording the old writer used
/// for line breaks.
fn escape_control_chars(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_control() {
            escaped.extend(character.escape_default());
        } else {
            escaped.push(character);
        }
    }
    escaped
}
