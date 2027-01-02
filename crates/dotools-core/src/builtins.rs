use chrono::{DateTime, Local, Utc};
use dotools_protocol::{ActionSpec, ItemId, ItemKind, ItemTarget, SearchItem};
use num_bigint::BigInt;
use num_rational::BigRational;
use num_traits::{Signed, ToPrimitive, Zero};
use uuid::Uuid;

/// Local search feedback is independent of the actionable result list.
#[derive(Default)]
pub struct LauncherSearch {
    /// Ranked results eligible for activation.
    pub items: Vec<SearchItem>,
    /// The expression used for a calculation or a hint for an explicit '=' query.
    pub calculation: Option<Result<String, CalculationError>>,
    /// Non-actionable explanation for a direct desktop input.
    pub direct_hint: Option<DirectHint>,
}

/// Direct-input explanations are local to the launcher, never IPC results.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectHint {
    /// A complete HTTPS address is required.
    Https,
    /// Only ordinary absolute local paths can be opened.
    LocalDirectory,
    /// The folder has disappeared or is not a directory.
    Missing,
    /// The system declined access to a path component.
    Denied,
    /// No matching system settings page is available.
    Unsupported,
}

/// Typed diagnostics for explicit calculator input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalculationError {
    /// Missing an operand.
    Incomplete,
    /// A parenthesis was unmatched.
    Parentheses,
    /// The divisor evaluated to zero.
    DivisionByZero,
    /// The operation or number format is not supported.
    Unsupported,
    /// Exceeded the length or nesting limit.
    Limit,
}

fn normalize_expression(input: &str) -> Result<String, CalculationError> {
    if input.len() > 256 {
        return Err(CalculationError::Limit);
    }
    Ok(input
        .chars()
        .map(|ch| match ch {
            '×' => '*',
            '÷' => '/',
            '−' => '-',
            '　' => ' ',
            '０'..='９' | '（' | '）' | '＋' | '－' | '．' | '＊' | '／' => {
                char::from((ch as u32 - 0xfee0) as u8)
            }
            _ => ch,
        })
        .collect())
}

/// Evaluates lightweight built-in instant utilities directly in the search bar (zero latency).
pub fn evaluate_instant_builtins(query: &str) -> Vec<SearchItem> {
    evaluate_builtins(query, false).items
}

// A compact phone number or year-month can also be two operands. Only
// surface these in ranked search where file matches can take precedence.
pub(crate) fn evaluate_search_builtins(query: &str) -> (LauncherSearch, bool) {
    let query = query.trim();
    let ambiguous_pair = query.split_once('-').is_some_and(|(a, b)| {
        digits(a)
            && digits(b)
            && ((a.len() == 3 && b.len() == 4)
                || (a.len() == 4 && b.len() == 2 && matches!(b.parse::<u8>(), Ok(1..=12))))
    });
    let files_first = ambiguous_pair || ambiguous_subtraction(query);
    (evaluate_builtins(query, ambiguous_pair), files_first)
}

fn evaluate_builtins(query: &str, ambiguous_pair: bool) -> LauncherSearch {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return LauncherSearch::default();
    }
    let mut items = Vec::new();
    let mut calculation = None;

    // 1. Instant calculator (`= 1 + 2 * 3` or pure arithmetic expression)
    let explicit = trimmed.strip_prefix('=');
    if explicit.is_some() || ambiguous_pair || looks_like_math(trimmed) {
        let result = explicit
            .map_or_else(
                || Ok(trimmed.to_owned()),
                |s| normalize_expression(s.trim()),
            )
            .and_then(|expr| {
                let (formatted, approximate) =
                    format_number(&eval_exact(&expr)?).ok_or(CalculationError::Limit)?;
                Ok((expr, formatted, approximate))
            });
        let (expr, formatted, approximate) = match result {
            Ok(values) => values,
            Err(error) => {
                return LauncherSearch {
                    items,
                    calculation: explicit.map(|_| Err(error)),
                    direct_hint: None,
                };
            }
        };
        items.push(SearchItem {
            id: ItemId::new(format!("calc:{formatted}")),
            kind: ItemKind::Calculator,
            target: ItemTarget::Builtin {
                command_id: "calculator".into(),
            },
            title: formatted.clone(),
            subtitle: Some(if approximate {
                format!("近似值 · {expr}（回车复制）")
            } else {
                format!("= {expr} (Enter to copy)")
            }),
            launch_preview: None,
            launch_manifest_digest: None,
            shortcut_label: None,
            source_hint: Some("Calculator".into()),
            icon: Some("🧮".into()),
            badge: Some(if approximate { "≈" } else { "Calc" }.into()),
            stale: false,
            primary_action: ActionSpec::ClipboardSet { text: formatted },
            secondary_actions: Vec::new(),
        });
        calculation = Some(Ok(expr));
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
            launch_preview: None,
            launch_manifest_digest: None,
            shortcut_label: None,
            source_hint: Some("DevTools".into()),
            icon: Some("🔑".into()),
            badge: Some("UUID".into()),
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
            launch_preview: None,
            launch_manifest_digest: None,
            shortcut_label: None,
            source_hint: Some("Timestamp".into()),
            icon: Some("🕒".into()),
            badge: Some("Time".into()),
            stale: false,
            primary_action: ActionSpec::ClipboardSet { text: secs },
            secondary_actions: Vec::new(),
        });
    } else if let Some(ts_str) = trimmed.strip_prefix("ts ").map(str::trim).or_else(|| {
        (matches!(trimmed.len(), 10 | 13) && trimmed.chars().all(|c| c.is_ascii_digit()))
            .then_some(trimmed)
    }) && let Ok(raw) = ts_str.parse::<i64>()
        && let Some(dt) = if ts_str.trim_start_matches(['-', '+']).len() == 13 {
            DateTime::<Utc>::from_timestamp_millis(raw)
        } else {
            DateTime::<Utc>::from_timestamp(raw, 0)
        }
    {
        let local_str = dt
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M:%S%.f %Z")
            .to_string();
        items.push(SearchItem {
            id: ItemId::new(format!("builtin:ts:{raw}")),
            kind: ItemKind::BuiltinCommand,
            target: ItemTarget::Builtin {
                command_id: "timestamp".into(),
            },
            title: local_str.clone(),
            subtitle: Some(format!("Unix {raw} → UTC {}", dt.to_rfc3339())),
            launch_preview: None,
            launch_manifest_digest: None,
            shortcut_label: None,
            source_hint: Some("Timestamp".into()),
            icon: Some("🕒".into()),
            badge: Some("Time".into()),
            stale: false,
            primary_action: ActionSpec::ClipboardSet { text: local_str },
            secondary_actions: Vec::new(),
        });
    }

    LauncherSearch {
        items,
        calculation,
        direct_hint: None,
    }
}

fn digits(word: &str) -> bool {
    !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit())
}

/// A long hyphenated number can also be a file identifier. Explicit math
/// and ordinary short expressions retain their immediate result priority.
fn ambiguous_subtraction(query: &str) -> bool {
    query.contains('-')
        && query.split('-').all(digits)
        && query.bytes().filter(u8::is_ascii_digit).count() >= 7
}

fn looks_like_math(s: &str) -> bool {
    if s.len() > 256 || !s.contains(['+', '-', '*', '/']) {
        return false;
    }
    // Dates and phone numbers are common filename queries. An explicit '='
    // always allows arithmetic, even for these ambiguous shapes.
    let date = s.split(['-', '/']).collect::<Vec<_>>();
    let year = |word: &str| word.len() == 4 && digits(word);
    let part = |word: &str| (1..=2).contains(&word.len()) && digits(word);
    let valid_date = |y: &str, m: &str, d: &str| {
        year(y)
            && part(m)
            && part(d)
            && chrono::NaiveDate::from_ymd_opt(
                y.parse().unwrap_or(0),
                m.parse().unwrap_or(0),
                d.parse().unwrap_or(0),
            )
            .is_some()
    };
    if match date.as_slice() {
        [a, b, c] => valid_date(a, b, c) || valid_date(c, b, a) || valid_date(c, a, b),
        [y, m] => year(y) && m.len() == 2 && valid_date(y, m, "1"),
        _ => false,
    } {
        return false;
    }

    let phone = s.strip_prefix('+').unwrap_or(s);
    let groups: Vec<_> = phone.split(['-', ' ']).collect();
    if groups.iter().all(|group| digits(group)) {
        let lengths = groups.iter().map(|g| g.len()).collect::<Vec<_>>();
        if (s.starts_with('+') && (9..=15).contains(&lengths.iter().sum::<usize>()))
            || matches!(lengths.as_slice(), [3, 4] | [3, 3, 4])
            || (phone.starts_with('1') && lengths == [3, 4, 4])
            || (phone.starts_with('0') && matches!(lengths.as_slice(), [3 | 4, 7 | 8]))
        {
            return false;
        }
    }
    let has_digit = s.chars().any(|c| c.is_ascii_digit());
    has_digit
        && s.chars().all(|c| {
            c.is_ascii_digit() || matches!(c, '+' | '-' | '*' | '/' | '(' | ')' | '.' | ' ')
        })
}

fn format_number(value: &BigRational) -> Option<(String, bool)> {
    if value.is_integer() {
        return Some((value.to_integer().to_string(), false));
    }
    // A reduced fraction has a terminating decimal iff its denominator
    // contains only factors of 2 and 5. Keep every digit in that case.
    let mut denominator = value.denom().clone();
    let mut places = 0;
    for factor in [2u8, 5u8] {
        let mut count = 0;
        while (&denominator % factor).is_zero() {
            denominator /= factor;
            count += 1;
        }
        places = places.max(count);
    }
    if denominator != BigInt::from(1) {
        let rounded = value.to_f64()?;
        let text = if rounded.abs() < 1e-6 || rounded.abs() >= 1e16 {
            format!("{rounded:e}")
        } else {
            rounded.to_string()
        };
        return Some((text, true));
    }
    let scaled = value.numer().abs() * BigInt::from(10).pow(places) / value.denom();
    let sign = if value.is_negative() { "-" } else { "" };
    let mut digits = scaled.to_string();
    let point = digits.len() as i32 - places as i32;
    let text = if point <= -6 {
        if digits.len() > 1 {
            digits.insert(1, '.');
        }
        format!("{sign}{digits}e{}", point - 1)
    } else if point <= 0 {
        format!("{sign}0.{}{digits}", "0".repeat((-point) as usize))
    } else {
        digits.insert(point as usize, '.');
        format!("{sign}{digits}")
    };
    Some((text, false))
}

const MAX_EXPR_DEPTH: usize = 64;

/// The f64 API rejects integers it cannot represent. The launcher formats the
/// exact result directly and is not subject to this conversion limit.
pub fn eval_arithmetic(input: &str) -> Option<f64> {
    let exact = eval_exact(input).ok()?;
    let value = exact.to_f64()?;
    if !value.is_finite() || (exact.is_integer() && BigRational::from_float(value)? != exact) {
        return None;
    }
    Some(value)
}

fn eval_exact(input: &str) -> Result<BigRational, CalculationError> {
    if input.len() > 256 {
        return Err(CalculationError::Limit);
    }
    let bytes = input.as_bytes();
    let mut pos = 0usize;
    let val = parse_expr(bytes, &mut pos, 0)?;
    skip_ws(bytes, &mut pos);
    match bytes.get(pos) {
        None => Ok(val),
        Some(b')') => Err(CalculationError::Parentheses),
        _ => Err(CalculationError::Unsupported),
    }
}

fn skip_ws(b: &[u8], pos: &mut usize) {
    while *pos < b.len() && b[*pos].is_ascii_whitespace() {
        *pos += 1;
    }
}

fn parse_expr(b: &[u8], pos: &mut usize, depth: usize) -> Result<BigRational, CalculationError> {
    if depth > MAX_EXPR_DEPTH {
        return Err(CalculationError::Limit);
    }
    let mut acc = parse_term(b, pos, depth)?;
    loop {
        skip_ws(b, pos);
        if *pos >= b.len() {
            break;
        }
        match b[*pos] {
            b'+' => {
                *pos += 1;
                acc += parse_term(b, pos, depth)?;
            }
            b'-' => {
                *pos += 1;
                acc -= parse_term(b, pos, depth)?;
            }
            _ => break,
        }
    }
    Ok(acc)
}

fn parse_term(b: &[u8], pos: &mut usize, depth: usize) -> Result<BigRational, CalculationError> {
    let mut acc = parse_factor(b, pos, depth)?;
    loop {
        skip_ws(b, pos);
        if *pos >= b.len() {
            break;
        }
        match b[*pos] {
            b'*' => {
                *pos += 1;
                acc *= parse_factor(b, pos, depth)?;
            }
            b'/' => {
                *pos += 1;
                let rhs = parse_factor(b, pos, depth)?;
                if rhs.is_zero() {
                    return Err(CalculationError::DivisionByZero);
                }
                acc /= rhs;
            }
            _ => break,
        }
    }
    Ok(acc)
}

fn parse_factor(b: &[u8], pos: &mut usize, depth: usize) -> Result<BigRational, CalculationError> {
    skip_ws(b, pos);
    let mut negative = false;
    while b.get(*pos) == Some(&b'-') {
        negative = !negative;
        *pos += 1;
        skip_ws(b, pos);
    }
    let value = parse_atom(b, pos, depth)?;
    Ok(if negative { -value } else { value })
}

fn parse_atom(b: &[u8], pos: &mut usize, depth: usize) -> Result<BigRational, CalculationError> {
    if *pos >= b.len() {
        return Err(CalculationError::Incomplete);
    }
    if b[*pos] == b'(' {
        *pos += 1;
        let v = parse_expr(b, pos, depth + 1)?;
        skip_ws(b, pos);
        if *pos < b.len() && b[*pos] == b')' {
            *pos += 1;
            return Ok(v);
        }
        return Err(if *pos == b.len() {
            CalculationError::Parentheses
        } else {
            CalculationError::Unsupported
        });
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
        return Err(if b[*pos] == b')' {
            CalculationError::Parentheses
        } else {
            CalculationError::Unsupported
        });
    }
    let token = std::str::from_utf8(&b[start..*pos]).map_err(|_| CalculationError::Unsupported)?;
    let places = token
        .split_once('.')
        .map_or(0, |(_, decimals)| decimals.len());
    let digits = token
        .replace('.', "")
        .parse::<BigInt>()
        .map_err(|_| CalculationError::Incomplete)?;
    Ok(BigRational::new(
        digits,
        BigInt::from(10).pow(places as u32),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calculator_limits_and_hints_only_apply_to_explicit_arithmetic() {
        for expr in [
            format!("={}1{}", "(".repeat(65), ")".repeat(65)),
            format!("={}", "0".repeat(257)),
            format!("={}", "０".repeat(86)),
        ] {
            let result = evaluate_search_builtins(&expr).0;
            assert_eq!(result.calculation, Some(Err(CalculationError::Limit)));
            assert!(result.items.is_empty());
        }
        for input in [
            "1/0",
            "2026-12-31",
            "010-12345678",
            "工作/（1＋2）",
            "目标×３",
        ] {
            assert!(evaluate_search_builtins(input).0.calculation.is_none());
        }
    }

    #[test]
    fn explicit_calculator_accepts_wide_punctuation_without_rewriting_other_queries() {
        for (expr, result) in [
            ("=12*34", "408"),
            ("=（1＋2）×３", "9"),
            ("=(1+2)*3", "9"),
            ("=１２．５÷５－１", "1.5"),
            ("=２＊３／２", "3"),
            ("=９００７１９９２５４７４０９９３＋０", "9007199254740993"),
        ] {
            let items = evaluate_instant_builtins(expr);
            assert!(
                matches!(&items[..],[item] if item.title==result && matches!(&item.primary_action,ActionSpec::ClipboardSet{text} if text==result)),
                "{expr}"
            );
        }
        for q in [
            "（1＋2）×３",
            "docs/１＋２",
            "cmd×３",
            "=1/0",
            "2026-12-31",
            "138-1234-5678",
        ] {
            assert!(evaluate_instant_builtins(q).is_empty(), "{q}");
        }
        assert_eq!(evaluate_instant_builtins("8-5")[0].title, "3");
    }

    #[test]
    fn dates_phones_milliseconds_and_parenthesis_depth_are_not_misread() {
        for q in [
            "2026-12-31",
            "2026/1/2",
            "01/15/2024",
            "15-01-2024",
            "2024-01",
            "555-1234",
            "010-12345678",
            "138-1234-5678",
            "+86 13812345678",
        ] {
            assert!(evaluate_instant_builtins(q).is_empty(), "{q}");
        }
        assert_eq!(evaluate_instant_builtins("=2026-12-31")[0].title, "1983");
        assert_eq!(evaluate_instant_builtins("10-3")[0].title, "7");
        assert_eq!(evaluate_instant_builtins("1500-12000")[0].title, "-10500");
        assert_eq!(evaluate_instant_builtins("1000-200-300")[0].title, "500");
        assert_eq!(evaluate_instant_builtins("=555-1234")[0].title, "-679");
        for q in ["ts 1700000000123", "1700000000123"] {
            let hit = &evaluate_instant_builtins(q)[0];
            assert!(
                hit.subtitle
                    .as_deref()
                    .unwrap()
                    .contains("2023-11-14T22:13:20.123")
            );
            assert!(hit.title.contains(".123"));
        }
        for depth in [21, 64, 65] {
            let expr = format!("{}--1{}", "(".repeat(depth), ")".repeat(depth));
            assert_eq!(
                eval_arithmetic(&expr),
                (depth <= MAX_EXPR_DEPTH).then_some(1.0)
            );
        }
    }

    #[test]
    fn display_and_clipboard_keep_large_integers_and_tiny_decimal_results() {
        for (expr, expected) in [
            ("9007199254740993+0", "9007199254740993"),
            ("9007199254740993-9007199254740992", "1"),
            ("0.1+0.2", "0.3"),
            ("-0.0000001-0", "-1e-7"),
            ("1/1000000", "0.000001"),
            ("-0.0-0", "0"),
        ] {
            let item = &evaluate_instant_builtins(expr)[0];
            assert_eq!(item.title, expected);
            assert!(
                matches!(&item.primary_action, ActionSpec::ClipboardSet { text } if text == expected)
            );
        }
        let tiny = &evaluate_instant_builtins("1/3000000")[0];
        assert_eq!(tiny.title.parse::<f64>().unwrap(), 1.0 / 3_000_000.0);
        assert!(tiny.title.ends_with("e-7"));
        assert!(tiny.subtitle.as_deref().unwrap().contains("近似"));
        assert_eq!(eval_arithmetic("9007199254740993+0"), None);
        assert_eq!(eval_arithmetic("1/0"), None);
    }
}
