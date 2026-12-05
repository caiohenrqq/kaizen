use regex_lite::Regex;
use std::sync::OnceLock;

const REDACTED: &str = "[REDACTED]";
const PRIVATE_KEY: &str = r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----.*?(?:-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----|\z)";

const CREDENTIALS: &[&str] = &[
    r"(?:github_pat_[A-Za-z0-9_]{20,}|gh[pousr]_[A-Za-z0-9]{20,}|glpat-[A-Za-z0-9_-]{20,}|npm_[A-Za-z0-9]{36,}|pypi-AgE[A-Za-z0-9_-]{50,})",
    r"\b(?:(?:AKIA|ASIA)[0-9A-Z]{16}|AIza[A-Za-z0-9_-]{35})\b",
    r"(?:^|[^A-Za-z])(?P<secret>(?:sk-|rk_live_|xox[abprs]-|xapp-)[A-Za-z0-9_-]{16,})",
    r"eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+|eyJ[A-Za-z0-9_+/=-]{40,}",
    r"[A-Za-z][A-Za-z0-9+.-]*://(?P<secret>[^:/@[:space:]]+:[^/@[:space:]]+)@",
    r"(?i:\bbearer[[:space:]]+)(?P<secret>[A-Za-z0-9._~+/=-]{6,})",
    r#"(?i:\b(?:secret[_-]?key(?:_base)?|(?:[a-z0-9_-]*[_-])?(?:password|passwd|secret|token|api[_-]?key|access[_-]?key|credentials?)|(?:access|auth|refresh|session)[_-]?token|authorization))(?:\\?"|')?[[:space:]]*(?:=>|[:=])[[:space:]]*(?P<secret>\\?"(?:[^"\\\r\n]|\\.)*(?:\\?"|$)|'[^'\r\n]*(?:'|$)|(?:(?i:bearer|basic)[[:space:]]+)?[^[:space:],;'"\x60}\]]+)"#,
];

pub(crate) fn append_stderr(error: &mut String, stderr: &[u8]) {
    let text = String::from_utf8_lossy(stderr);
    if let Some(detail) = text
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .and_then(scrub)
        .filter(|line| !line.trim().is_empty())
    {
        error.push_str(": ");
        error.extend(detail.chars().take(200));
    }
}

struct Patterns {
    terminal: Regex,
    private_key: Regex,
    credentials: Vec<Regex>,
}

fn patterns() -> Option<&'static Patterns> {
    static PATTERNS: OnceLock<Option<Patterns>> = OnceLock::new();
    PATTERNS
        .get_or_init(|| {
            Some(Patterns {
                terminal: Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").ok()?,
                private_key: Regex::new(PRIVATE_KEY).ok()?,
                credentials: CREDENTIALS
                    .iter()
                    .map(|pattern| Regex::new(pattern))
                    .collect::<Result<_, _>>()
                    .ok()?,
            })
        })
        .as_ref()
}

pub(super) fn scrub(input: &str) -> Option<String> {
    let patterns = patterns()?;
    let mut text = patterns.terminal.replace_all(input, "").into_owned();
    // Dropping invisible formatting before matching keeps it from splitting credentials.
    text.retain(|ch| {
        matches!(ch, '\n' | '\r' | '\t')
            || !(ch.is_control()
                || matches!(
                    ch,
                    '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{180b}'..='\u{180f}'
                    | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}' | '\u{fe00}'..='\u{fe0f}'
                    | '\u{feff}' | '\u{e0000}'..='\u{e0fff}'
                ))
    });
    let text = patterns.private_key.replace_all(&text, REDACTED);

    // Take all spans from the same text so an inner match cannot expose a suffix.
    let mut spans = Vec::new();
    for regex in &patterns.credentials {
        for captures in regex.captures_iter(&text) {
            if let Some(matched) = captures.name("secret").or_else(|| captures.get(0)) {
                spans.push((matched.start(), matched.end()));
            }
        }
    }
    spans.sort_unstable();
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end) in spans {
        if start >= cursor {
            output.push_str(&text[cursor..start]);
            output.push_str(REDACTED);
        }
        cursor = cursor.max(end);
    }
    output.push_str(&text[cursor..]);
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::scrub;

    #[test]
    fn removes_credentials_and_keeps_normal_text() {
        let ordinary = "No, keep the task-aaaaaaaaaaaaaaaa identifier. Basic examples are fine. Não mude o nome.";
        assert_eq!(scrub(ordinary).as_deref(), Some(ordinary));
        for (input, wanted) in [
            (
                "password='example value' then continue",
                "password=[REDACTED] then continue",
            ),
            ("OPENAI_API_KEY=example-value", "OPENAI_API_KEY=[REDACTED]"),
            (
                r#"{"accessToken":"example-value","visible":true}"#,
                r#"{"accessToken":[REDACTED],"visible":true}"#,
            ),
            (
                "https://sample:example-value@example.invalid/path",
                "https://[REDACTED]@example.invalid/path",
            ),
        ] {
            assert_eq!(scrub(input).as_deref(), Some(wanted));
        }
        // Assemble key markers at runtime so secret scanners never flag this fixture.
        let marker = |edge: &str, kind: &str| format!("-----{edge} {kind}PRIVATE KEY-----");
        let key = format!(
            "{}\nsynthetic body\n{}\nKeep this",
            marker("BEGIN", ""),
            marker("END", "")
        );
        assert_eq!(scrub(&key).as_deref(), Some("[REDACTED]\nKeep this"));
        let unterminated = format!("{}\nsynthetic body", marker("BEGIN", "OPENSSH "));
        assert_eq!(scrub(&unterminated).as_deref(), Some("[REDACTED]"));
        let fake = format!("Use Bearer ghp_{}.suffix and continue", "z".repeat(28));
        assert_eq!(
            scrub(&fake).as_deref(),
            Some("Use Bearer [REDACTED] and continue")
        );
        let split = format!("Use ghp_{}\u{200b}{} now", "z".repeat(12), "z".repeat(12));
        assert_eq!(scrub(&split).as_deref(), Some("Use [REDACTED] now"));
    }
}
