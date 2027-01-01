use chrono::{DateTime, Local, TimeZone, Utc};
use dotools_protocol::{ActionSpec, ItemId, ItemKind, ItemTarget, SearchItem};
use uuid::Uuid;

/// Evaluates lightweight built-in instant utilities directly in the search bar (zero latency).
pub fn evaluate_instant_builtins(query: &str) -> Vec<SearchItem> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut items = Vec::new();

    // 1. Instant calculator (`= 1 + 2 * 3` or pure arithmetic expression)
    if let Some(expr) = trimmed
        .strip_prefix('=')
        .map(str::trim)
        .or_else(|| looks_like_math(trimmed).then_some(trimmed))
        && let Some(val) = eval_arithmetic(expr)
    {
        let formatted = format_number(val);
        items.push(SearchItem {
            id: ItemId::new(format!("calc:{formatted}")),
            kind: ItemKind::Calculator,
            target: ItemTarget::Builtin {
                command_id: "calculator".into(),
            },
            title: formatted.clone(),
            subtitle: Some(format!("= {expr} (Enter to copy)")),
            source_hint: Some("Calculator".into()),
            icon: Some("🧮".into()),
            badge: Some("Calc".into()),
            pinned: false,
            stale: false,
            primary_action: ActionSpec::ClipboardSet { text: formatted },
            secondary_actions: Vec::new(),
        });
    }

    // 2. Instant UUID generator (`uuid`)
    if trimmed.eq_ignore_ascii_case("uuid") {
        let id_str = Uuid::new_v4().to_string();
        items.push(SearchItem {
            id: ItemId::new("builtin:uuid"),
            kind: ItemKind::BuiltinCommand,
            target: ItemTarget::Builtin {
                command_id: "uuid".into(),
            },
            title: id_str.clone(),
            subtitle: Some("Generate UUID v4 (Enter to copy)".into()),
            source_hint: Some("DevTools".into()),
            icon: Some("🔑".into()),
            badge: Some("UUID".into()),
            pinned: false,
            stale: false,
            primary_action: ActionSpec::ClipboardSet { text: id_str },
            secondary_actions: Vec::new(),
        });
    }

    // 3. Timestamp converter (`ts` / `ts 1700000000` / 10-digit unix timestamp)
    if trimmed.eq_ignore_ascii_case("ts") || trimmed.eq_ignore_ascii_case("now") {
        let now = Utc::now();
        let secs = now.timestamp().to_string();
        items.push(SearchItem {
            id: ItemId::new("builtin:ts-now"),
            kind: ItemKind::BuiltinCommand,
            target: ItemTarget::Builtin {
                command_id: "timestamp".into(),
            },
            title: secs.clone(),
            subtitle: Some(format!(
                "UTC: {} | Local: {}",
                now.format("%Y-%m-%d %H:%M:%S"),
                now.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S")
            )),
            source_hint: Some("Timestamp".into()),
            icon: Some("🕒".into()),
            badge: Some("Time".into()),
            pinned: false,
            stale: false,
            primary_action: ActionSpec::ClipboardSet { text: secs },
            secondary_actions: Vec::new(),
        });
    } else if let Some(ts_str) = trimmed.strip_prefix("ts ").map(str::trim).or_else(|| {
        (trimmed.len() == 10 && trimmed.chars().all(|c| c.is_ascii_digit())).then_some(trimmed)
    }) && let Ok(secs) = ts_str.parse::<i64>()
        && let Some(dt) = DateTime::<Utc>::from_timestamp(secs, 0)
    {
        let local_str = Local
            .timestamp_opt(secs, 0)
            .single()
            .map(|d| d.format("%Y-%m-%d %H:%M:%S %Z").to_string())
            .unwrap_or_else(|| dt.to_rfc3339());
        items.push(SearchItem {
            id: ItemId::new(format!("builtin:ts:{secs}")),
            kind: ItemKind::BuiltinCommand,
            target: ItemTarget::Builtin {
                command_id: "timestamp".into(),
            },
            title: local_str.clone(),
            subtitle: Some(format!("Unix {secs} → UTC {}", dt.to_rfc3339())),
            source_hint: Some("Timestamp".into()),
            icon: Some("🕒".into()),
            badge: Some("Time".into()),
            pinned: false,
            stale: false,
            primary_action: ActionSpec::ClipboardSet { text: local_str },
            secondary_actions: Vec::new(),
        });
    }

    items
}

fn looks_like_math(s: &str) -> bool {
    let has_op = s.contains('+') || s.contains('-') || s.contains('*') || s.contains('/');
    let has_digit = s.chars().any(|c| c.is_ascii_digit());
    has_op
        && has_digit
        && s.chars().all(|c| {
            c.is_ascii_digit() || matches!(c, '+' | '-' | '*' | '/' | '(' | ')' | '.' | ' ')
        })
}

fn format_number(v: f64) -> String {
    if (v.fract()).abs() < 1e-10 && v.abs() < 1e15 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

const MAX_EXPR_DEPTH: usize = 64;

/// Safe recursive-descent arithmetic evaluator (+, -, *, /, parentheses, unary minus)
/// with explicit recursion depth budget (P1-11).
pub fn eval_arithmetic(input: &str) -> Option<f64> {
    if input.len() > 256 {
        return None;
    }
    let bytes = input.as_bytes();
    let mut pos = 0usize;
    let val = parse_expr(bytes, &mut pos, 0)?;
    skip_ws(bytes, &mut pos);
    if pos == bytes.len() && val.is_finite() {
        Some(val)
    } else {
        None
    }
}

fn skip_ws(b: &[u8], pos: &mut usize) {
    while *pos < b.len() && b[*pos].is_ascii_whitespace() {
        *pos += 1;
    }
}

fn parse_expr(b: &[u8], pos: &mut usize, depth: usize) -> Option<f64> {
    if depth >= MAX_EXPR_DEPTH {
        return None;
    }
    let mut acc = parse_term(b, pos, depth + 1)?;
    loop {
        skip_ws(b, pos);
        if *pos >= b.len() {
            break;
        }
        match b[*pos] {
            b'+' => {
                *pos += 1;
                acc += parse_term(b, pos, depth + 1)?;
            }
            b'-' => {
                *pos += 1;
                acc -= parse_term(b, pos, depth + 1)?;
            }
            _ => break,
        }
    }
    Some(acc)
}

fn parse_term(b: &[u8], pos: &mut usize, depth: usize) -> Option<f64> {
    if depth >= MAX_EXPR_DEPTH {
        return None;
    }
    let mut acc = parse_factor(b, pos, depth + 1)?;
    loop {
        skip_ws(b, pos);
        if *pos >= b.len() {
            break;
        }
        match b[*pos] {
            b'*' => {
                *pos += 1;
                acc *= parse_factor(b, pos, depth + 1)?;
            }
            b'/' => {
                *pos += 1;
                let rhs = parse_factor(b, pos, depth + 1)?;
                if rhs == 0.0 {
                    return None;
                }
                acc /= rhs;
            }
            _ => break,
        }
    }
    Some(acc)
}

fn parse_factor(b: &[u8], pos: &mut usize, depth: usize) -> Option<f64> {
    if depth >= MAX_EXPR_DEPTH {
        return None;
    }
    skip_ws(b, pos);
    if *pos >= b.len() {
        return None;
    }
    if b[*pos] == b'-' {
        *pos += 1;
        return Some(-parse_factor(b, pos, depth + 1)?);
    }
    if b[*pos] == b'(' {
        *pos += 1;
        let v = parse_expr(b, pos, depth + 1)?;
        skip_ws(b, pos);
        if *pos < b.len() && b[*pos] == b')' {
            *pos += 1;
            return Some(v);
        }
        return None;
    }
    let start = *pos;
    let mut seen_dot = false;
    while *pos < b.len() {
        match b[*pos] {
            b'0'..=b'9' => *pos += 1,
            b'.' if !seen_dot => {
                seen_dot = true;
                *pos += 1;
            }
            _ => break,
        }
    }
    if *pos == start {
        return None;
    }
    std::str::from_utf8(&b[start..*pos]).ok()?.parse().ok()
}
