//! 统一脱敏与允许列表：覆盖终端文本、结构化 JSON、错误详情、落盘附件与采集异常。

const SENSITIVE_KEYS: &[&str] = &[
    "authorization",
    "auth",
    "bearer",
    "cookie",
    "set-cookie",
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "api_key",
    "apikey",
    "access_key",
    "private_key",
    "client_secret",
    "secret",
    "password",
    "passwd",
    "pwd",
    "session",
    "sessionid",
    "sid",
    "credential",
    "jwt",
    "otp",
];

/// 对 HiLog tag 执行允许列表校验与敏感词脱敏。
pub fn redact_tag(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(':');
    if trimmed.is_empty() {
        return "<unknown-tag>".into();
    }
    let (domain, tag) = match trimmed.split_once('/') {
        Some((d, t)) if is_safe_ident(d) => (Some(d), t),
        _ => (None, trimmed),
    };
    if !is_safe_tag_chars(tag) || contains_sensitive_marker(tag) {
        return match domain {
            Some(d) => format!("{d}/<redacted-tag>"),
            None => "<redacted-tag>".into(),
        };
    }
    let out = match domain {
        Some(d) => format!("{d}/{tag}"),
        None => tag.to_string(),
    };
    out.chars().take(64).collect()
}

/// 统一脱敏一段任意文本（日志正文、异常、URL、采集错误详情等）。
pub fn redact_text(input: &str, extra_secrets: &[String]) -> String {
    let mut text = input.to_string();
    for secret in extra_secrets {
        if !secret.is_empty() && text.contains(secret.as_str()) {
            text = text.replace(secret.as_str(), "<redacted>");
        }
    }
    text = redact_urls(&text);
    text = redact_headers_and_schemes(&text);
    text = redact_kv_tokens(&text);
    text = redact_token_shapes(&text);
    text
}

/// 对 URL 仅保留 scheme + host + port + 规范化路径（剥离 userinfo、query 与 fragment）。
pub fn sanitize_url_origin_and_path(url: &str) -> String {
    let trimmed = url.trim();
    for scheme in ["https://", "http://", "wss://", "ws://"] {
        if let Some(rest) = trimmed.strip_prefix(scheme) {
            let end_authority = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            let authority = &rest[..end_authority];
            let host_port = match authority.rsplit_once('@') {
                Some((_, hp)) => hp,
                None => authority,
            };
            let tail = &rest[end_authority..];
            let path_end = tail.find(['?', '#']).unwrap_or(tail.len());
            let path = if path_end == 0 { "" } else { &tail[..path_end] };
            let has_q = tail[path_end..].starts_with('?');
            let has_f = tail[path_end..].contains('#');
            let mut out = format!("{scheme}{host_port}{path}");
            if has_q {
                out.push_str("?<redacted>");
            } else if has_f {
                out.push_str("#<redacted>");
            }
            return out;
        }
    }
    redact_text(trimmed, &[])
}

fn is_safe_ident(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 24
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

fn is_safe_tag_chars(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn contains_sensitive_marker(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    if lower.contains("nevershare") || lower.contains("secret") {
        return true;
    }
    SENSITIVE_KEYS.iter().any(|k| {
        if let Some(pos) = lower.find(k) {
            let before_ok = pos == 0 || !lower.as_bytes()[pos - 1].is_ascii_alphanumeric();
            let end = pos + k.len();
            let after_ok = end == lower.len() || !lower.as_bytes()[end].is_ascii_alphanumeric();
            before_ok && after_ok
        } else {
            false
        }
    })
}

fn redact_urls(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some((idx, scheme)) = find_next_scheme(rest) {
        out.push_str(&rest[..idx]);
        let after = &rest[idx..];
        let end = after
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '"' | '\'' | '>' | '<' | ')' | ']' | '}' | ',')
            })
            .unwrap_or(after.len());
        let raw_url = &after[..end];
        let _ = scheme;
        out.push_str(&sanitize_url_origin_and_path(raw_url));
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

fn find_next_scheme(s: &str) -> Option<(usize, &'static str)> {
    ["https://", "http://", "wss://", "ws://"]
        .into_iter()
        .filter_map(|sc| s.find(sc).map(|i| (i, sc)))
        .min_by_key(|(i, _)| *i)
}

fn redact_headers_and_schemes(input: &str) -> String {
    let mut lines = Vec::new();
    for line in input.split('\n') {
        lines.push(redact_schemes_in_line(line));
    }
    lines.join("\n")
}

fn redact_schemes_in_line(line: &str) -> String {
    let tokens: Vec<&str> = line.split(' ').collect();
    let mut out: Vec<String> = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        let clean = tok.trim_matches(|c: char| matches!(c, ',' | ';' | '"' | '\'' | '(' | ')'));
        let lower = clean.to_ascii_lowercase();
        if matches!(lower.as_str(), "bearer" | "basic") && i + 1 < tokens.len() {
            out.push(tok.to_string());
            out.push("<redacted>".into());
            i += 2;
            while i < tokens.len() && tokens[i].is_empty() {
                i += 1;
            }
            continue;
        }
        if matches!(lower.as_str(), "authorization:" | "cookie:" | "set-cookie:") {
            out.push(tok.to_string());
            if i + 1 < tokens.len() {
                let next_lower = tokens[i + 1].to_ascii_lowercase();
                if matches!(next_lower.as_str(), "bearer" | "basic") && i + 2 < tokens.len() {
                    out.push(tokens[i + 1].to_string());
                    out.push("<redacted>".into());
                    i += 3;
                    continue;
                }
                out.push("<redacted>".into());
                i += 2;
                continue;
            }
        }
        out.push(tok.to_string());
        i += 1;
    }
    out.join(" ")
}

fn redact_kv_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if let Some((key_end, sep_end, val_end)) = match_sensitive_kv(input, i) {
            out.push_str(&input[i..sep_end]);
            let raw_val = &input[sep_end..val_end];
            if raw_val.starts_with('"') && raw_val.ends_with('"') && raw_val.len() >= 2 {
                out.push_str("\"<redacted>\"");
            } else if raw_val.starts_with('\'') && raw_val.ends_with('\'') && raw_val.len() >= 2 {
                out.push_str("'<redacted>'");
            } else {
                out.push_str("<redacted>");
            }
            let _ = key_end;
            i = val_end;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn match_sensitive_kv(s: &str, start: usize) -> Option<(usize, usize, usize)> {
    let bytes = s.as_bytes();
    if start > 0 {
        let prev = bytes[start - 1];
        if prev.is_ascii_alphanumeric() || prev == b'_' {
            return None;
        }
    }
    let mut end = start;
    while end < bytes.len()
        && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'_' | b'-'))
    {
        end += 1;
    }
    if end == start {
        return None;
    }
    let key = &s[start..end];
    let key_lower = key.to_ascii_lowercase();
    let is_sens = SENSITIVE_KEYS.iter().any(|k| {
        key_lower == *k
            || key_lower.ends_with(&format!("_{k}"))
            || key_lower.ends_with(&format!("-{k}"))
    });
    if !is_sens {
        return None;
    }
    let mut p = end;
    if p < bytes.len() && matches!(bytes[p], b'"' | b'\'') {
        p += 1;
    }
    while p < bytes.len() && bytes[p] == b' ' {
        p += 1;
    }
    if p >= bytes.len() || !matches!(bytes[p], b'=' | b':') {
        return None;
    }
    p += 1;
    while p < bytes.len() && bytes[p] == b' ' {
        p += 1;
    }
    if p >= bytes.len() {
        return None;
    }
    let val_start = p;
    let val_end = if matches!(bytes[p], b'"' | b'\'') {
        let quote = bytes[p];
        p += 1;
        while p < bytes.len() && bytes[p] != quote && bytes[p] != b'\n' {
            if bytes[p] == b'\\' && p + 1 < bytes.len() {
                p += 2;
            } else {
                p += 1;
            }
        }
        if p < bytes.len() && bytes[p] == quote {
            p + 1
        } else {
            p
        }
    } else {
        while p < bytes.len()
            && !bytes[p].is_ascii_whitespace()
            && !matches!(bytes[p], b',' | b';' | b'&' | b')' | b']' | b'}' | b'"' | b'\'')
        {
            p += 1;
        }
        p
    };
    if val_end <= val_start {
        return None;
    }
    Some((end, val_start, val_end))
}

fn redact_token_shapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let bytes = input.as_bytes();
    while i < bytes.len() {
        if bytes[i].is_ascii_alphanumeric() {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric()
                    || matches!(bytes[i], b'_' | b'-' | b'.' | b'+'))
            {
                i += 1;
            }
            let word = &input[start..i];
            if looks_like_secret_token(word) {
                out.push_str("<redacted>");
            } else {
                out.push_str(word);
            }
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn looks_like_secret_token(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    if lower.contains("nevershare_")
        || lower.starts_with("secret_")
        || lower.starts_with("secret-")
        || lower.contains("_secret_")
        || lower.ends_with("_secret")
    {
        return true;
    }
    if (word.starts_with("sk-") || word.starts_with("ghp_") || word.starts_with("gho_"))
        && word.len() >= 12
    {
        return true;
    }
    // JWT: eyJ... . eyJ...
    if word.starts_with("eyJ") && word.matches('.').count() >= 1 && word.len() >= 16 {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_urls_headers_kvs_tags_and_synthetic_markers() {
        assert_eq!(redact_tag("A01/MyApp"), "A01/MyApp");
        assert_eq!(redact_tag("A01/Auth_token=SECRET_1"), "A01/<redacted-tag>");
        assert_eq!(redact_tag("A01/MySecretTag"), "A01/<redacted-tag>");

        let line = "req https://user:pw@api.example.invalid/pay?token=SECRET_URL_2&a=1#frag Authorization: Bearer SECRET_BEARER_3 Cookie: sid=SECRET_COOKIE_4 password=SECRET_PASS_5 marker=NEVERSHARE_QA_993";
        let clean = redact_text(line, &[]);
        assert!(clean.contains("https://api.example.invalid/pay?<redacted>"), "{clean}");
        for s in [
            "user:pw",
            "SECRET_URL_2",
            "SECRET_BEARER_3",
            "SECRET_COOKIE_4",
            "SECRET_PASS_5",
            "NEVERSHARE_QA_993",
            "frag",
        ] {
            assert!(!clean.contains(s), "leaked {s} in {clean}");
        }
    }
}
