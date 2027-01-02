use nucleo_matcher::{Matcher, Utf32Str, Utf32String};
use pinyin::ToPinyin;

// Resolve common polyphonic phrases as a unit. This keeps the number of
// indexed forms bounded even for long names with many ambiguous characters.
const READINGS: &[(&str, &str, &str)] = &[
    ("重庆", "chongqing", "cq"),
    ("重启", "chongqi", "cq"),
    ("重复", "chongfu", "cf"),
    ("音乐", "yinyue", "yy"),
    ("乐器", "yueqi", "yq"),
    ("乐队", "yuedui", "yd"),
    ("银行", "yinhang", "yh"),
    ("行业", "hangye", "hy"),
    ("行情", "hangqing", "hq"),
    ("会计", "kuaiji", "kj"),
    ("长城", "changcheng", "cc"),
    ("长安", "changan", "ca"),
    ("长沙", "changsha", "cs"),
    ("长江", "changjiang", "cj"),
];

/// Pre-segment once, not once per keystroke. Preserve Latin text and extensions
/// on both phonetic forms (e.g. 项目预算明细.xlsx -> xmysmx.xlsx).
#[derive(Clone)]
pub(crate) struct Terms {
    title: Utf32String,
    phonetic: Box<[Utf32String]>,
}

impl Terms {
    pub fn new(text: &str) -> Self {
        let lower = text.to_lowercase();
        let mut full = String::new();
        let mut initials = String::new();
        if !lower.is_ascii() {
            let mut rest = lower.as_str();
            while let Some(c) = rest.chars().next() {
                if !c.is_ascii()
                    && let Some(&(phrase, reading, letters)) = READINGS
                        .iter()
                        .find(|(phrase, _, _)| rest.starts_with(phrase))
                {
                    full.push_str(reading);
                    initials.push_str(letters);
                    rest = &rest[phrase.len()..];
                    continue;
                }
                rest = &rest[c.len_utf8()..];
                if let Some(py) = c.to_pinyin() {
                    full.push_str(py.plain());
                    initials.push_str(py.first_letter());
                } else {
                    full.push(c);
                    initials.push(c);
                }
            }
        }
        let mut phonetic = Vec::new();
        if !full.is_empty() && full != lower {
            if full.contains('ü') {
                phonetic.push(full.replace('ü', "v").into());
                phonetic.push(full.replace('ü', "u").into());
            }
            phonetic.push(full.into());
            phonetic.push(initials.into());
        }
        Self {
            title: lower.into(),
            phonetic: phonetic.into_boxed_slice(),
        }
    }
}

pub(crate) struct Query {
    pub text: String,
    words: Vec<Utf32String>,
    matcher: Matcher,
}

impl Query {
    pub fn new(text: &str) -> Self {
        let text = text.trim().to_lowercase();
        // Keep the full query for exact keywords and prefix arguments. Matching
        // can switch between Han and phonetic forms even without spaces.
        let mut words = Vec::new();
        for word in text.split_whitespace() {
            let mut start = 0;
            let mut previous = ' ';
            for (i, current) in word.char_indices() {
                if (previous.is_ascii_alphabetic() && current.to_pinyin().is_some())
                    || (current.is_ascii_alphabetic() && previous.to_pinyin().is_some())
                {
                    words.push(Utf32String::from(&word[start..i]));
                    start = i;
                }
                previous = current;
            }
            words.push(Utf32String::from(&word[start..]));
        }
        let mut matcher = Matcher::default();
        matcher.config.normalize = false;
        matcher.config.prefer_prefix = true;
        Self {
            text,
            words,
            matcher,
        }
    }

    pub fn score(&mut self, terms: &Terms) -> Option<i64> {
        if self.words.is_empty() {
            return None;
        }
        self.words.iter().try_fold(0, |sum, word| {
            let score = Self::score_word(&mut self.matcher, terms, word.slice(..))?;
            Some(sum + score)
        })
    }

    fn score_word(matcher: &mut Matcher, terms: &Terms, needle: Utf32Str<'_>) -> Option<i64> {
        let title = terms.title.slice(..);
        let forms = terms.phonetic.iter().map(|s| s.slice(..));
        // Literal matches have precedence. Avoid running three dynamic
        // programming searches for every common filename prefix or substring.
        if let Some(score) = literal(title, needle) {
            return Some(score + 80);
        }
        if let Some(score) = forms.clone().filter_map(|s| literal(s, needle)).max() {
            return Some(score);
        }
        std::iter::once(title)
            .chain(forms)
            .filter_map(|haystack| matcher.fuzzy_match(haystack, needle))
            .max()
            .map(i64::from)
    }
}

fn literal(haystack: Utf32Str<'_>, needle: Utf32Str<'_>) -> Option<i64> {
    let pos = match (haystack, needle) {
        (Utf32Str::Ascii(h), Utf32Str::Ascii(n)) => h.windows(n.len()).position(|s| s == n)?,
        (Utf32Str::Unicode(h), Utf32Str::Unicode(n)) => h.windows(n.len()).position(|s| s == n)?,
        _ => return None,
    };
    let bonus = if needle.len() == haystack.len() {
        240
    } else if pos == 0 {
        100
    } else {
        60
    };
    Some(bonus + needle.len() as i64 * 24)
}
