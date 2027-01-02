use nucleo_matcher::{Matcher, Utf32Str, Utf32String};
use pinyin::ToPinyin;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

fn normalized(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    text.nfkc().flat_map(char::to_lowercase).collect()
}

// Fold accents on Latin letters only. Other scripts can encode distinct
// letters using combining marks. Always keep the original spelling too.
fn unaccented(text: &str) -> Option<Utf32String> {
    if text.is_ascii() {
        return None;
    }
    let mut latin = false;
    let folded: String = text
        .nfd()
        .filter(|&c| {
            if is_combining_mark(c) {
                return !latin;
            }
            latin = c.is_ascii_alphabetic();
            true
        })
        .nfc()
        .collect();
    (folded != text && !folded.is_empty()).then(|| folded.into())
}

// Group by the first character so adding office vocabulary does not force a
// full dictionary scan at each character. Match complete words left to right:
// 年会 + 计划 must not produce the 会计 reading.
type Reading = (&'static str, &'static str, &'static str);
fn phrase_reading(first: char, rest: &str) -> Option<Reading> {
    let words: &[Reading] = match first {
        '执' => &[("执行", "zhixing", "zx")],
        '年' => &[("年会", "nianhui", "nh")],
        '出' => &[("出行", "chuxing", "cx"), ("出差", "chuchai", "cc")],
        '严' => &[("严重", "yanzhong", "yz")],
        '快' => &[("快乐", "kuaile", "kl")],
        '成' => &[("成长", "chengzhang", "cz")],
        '重' => &[
            ("重庆", "chongqing", "cq"),
            ("重启", "chongqi", "cq"),
            ("重复", "chongfu", "cf"),
            ("重新", "chongxin", "cx"),
            ("重命名", "chongmingming", "cmm"),
            ("重签", "chongqian", "cq"),
            ("重置", "chongzhi", "cz"),
            ("重构", "chonggou", "cg"),
            ("重试", "chongshi", "cs"),
            ("重做", "chongzuo", "cz"),
            ("重组", "chongzu", "cz"),
            ("重发", "chongfa", "cf"),
        ],
        '音' => &[("音乐", "yinyue", "yy")],
        '乐' => &[("乐器", "yueqi", "yq"), ("乐队", "yuedui", "yd")],
        '银' => &[("银行", "yinhang", "yh")],
        '行' => &[("行业", "hangye", "hy"), ("行情", "hangqing", "hq")],
        '会' => &[("会计", "kuaiji", "kj")],
        '长' => &[
            ("长城", "changcheng", "cc"),
            ("长安", "changan", "ca"),
            ("长沙", "changsha", "cs"),
            ("长江", "changjiang", "cj"),
            ("长期", "changqi", "cq"),
            ("长途", "changtu", "ct"),
            ("长度", "changdu", "cd"),
            ("长假", "changjia", "cj"),
            ("长效", "changxiao", "cx"),
        ],
        '时' => &[("时长", "shichang", "sc")],
        '延' => &[("延长", "yanchang", "yc")],
        '差' => &[("差旅", "chailü", "cl")],
        '调' => &[
            ("调整", "tiaozheng", "tz"),
            ("调休", "tiaoxiu", "tx"),
            ("调试", "tiaoshi", "ts"),
            ("调薪", "tiaoxin", "tx"),
            ("调价", "tiaojia", "tj"),
            ("调解", "tiaojie", "tj"),
        ],
        '协' => &[("协调", "xietiao", "xt")],
        '还' => &[("还款", "huankuan", "hk"), ("还贷", "huandai", "hd")],
        '归' => &[("归还", "guihuan", "gh")],
        '偿' => &[("偿还", "changhuan", "ch")],
        '退' => &[("退还", "tuihuan", "th")],
        '校' => &[
            ("校对", "jiaodui", "jd"),
            ("校验", "jiaoyan", "jy"),
            ("校准", "jiaozhun", "jz"),
            ("校正", "jiaozheng", "jz"),
        ],
        _ => return None,
    };
    words
        .iter()
        .copied()
        .find(|(phrase, _, _)| rest.starts_with(phrase))
}

/// Pre-segment once, not once per keystroke. Preserve Latin text and extensions
/// on both phonetic forms (e.g. 项目预算明细.xlsx -> xmysmx.xlsx).
#[derive(Clone)]
pub(crate) struct Terms {
    title: Utf32String,
    alternatives: Box<[Utf32String]>,
}

// Index two complete readings at most. Never enumerate combinations of
// ambiguous words. The character reading covers unrecognized word boundaries.
fn phonetics(lower: &str, phrases: bool) -> (String, String, bool) {
    let mut full = String::new();
    let mut initials = String::new();
    let mut used_phrase = false;
    let mut rest = lower;
    while let Some(c) = rest.chars().next() {
        if phrases
            && !c.is_ascii()
            && let Some((phrase, reading, letters)) = phrase_reading(c, rest)
        {
            used_phrase = true;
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
    (full, initials, used_phrase)
}

fn phonetic_forms(lower: &str, mut emit: impl FnMut(String, bool)) {
    if lower.is_ascii() {
        return;
    }
    let (full, initials, used_phrase) = phonetics(lower, true);
    if used_phrase {
        let (plain, letters, _) = phonetics(lower, false);
        if plain != full {
            emit(plain, false);
        }
        if letters != initials {
            emit(letters, true);
        }
    }
    if full != lower {
        if full.contains('ü') {
            emit(full.replace('ü', "v"), false);
            emit(full.replace('ü', "u"), false);
        }
        emit(full, false);
        emit(initials, true);
    }
}

impl Terms {
    pub fn new(text: &str) -> Self {
        let lower = normalized(text);
        let mut alternatives = Vec::new();
        alternatives.extend(unaccented(&lower));
        phonetic_forms(&lower, |form, _| alternatives.push(form.into()));
        Self {
            title: lower.into(),
            alternatives: alternatives.into_boxed_slice(),
        }
    }
}

/// Canonical key shared by application ranking and plugin conflict checks.
pub fn binding_key(text: &str) -> String {
    let lower = normalized(text.trim());
    unaccented(&lower)
        .map(|folded| folded.slice(..).to_string())
        .unwrap_or(lower)
}

/// Separate initials from exact app names and full readings. All forms have
/// the same search priority, but only the latter reserve a plugin binding.
#[derive(Default)]
pub struct AppBindings {
    pub names: Vec<String>,
    pub initials: Vec<String>,
}

impl AppBindings {
    pub fn new(name: &str) -> Self {
        let mut bindings = Self::default();
        let lower = normalized(name.trim());
        if !lower.is_empty() {
            bindings.names.push(binding_key(&lower));
            phonetic_forms(&lower, |form, initials| {
                if initials {
                    bindings.initials.push(binding_key(&form));
                } else {
                    bindings.names.push(binding_key(&form));
                }
            });
        }
        bindings
    }
}

/// Exact spellings, full pinyin and initials used to find an installed app.
pub fn app_bindings(name: &str) -> Vec<String> {
    let AppBindings {
        mut names,
        initials,
    } = AppBindings::new(name);
    names.extend(initials);
    names.sort_unstable();
    names.dedup();
    names
}

pub(crate) struct Query {
    pub binding: String,
    pub text: String,
    words: Vec<(Utf32String, Option<Utf32String>)>,
    phrase: Option<Utf32String>,
    matcher: Matcher,
}

impl Query {
    pub fn new(text: &str) -> Self {
        let text = text.trim();
        // Keep the full query for exact keywords and prefix arguments. Matching
        // can switch between Han and phonetic forms even without spaces.
        let mut words = Vec::new();
        let push_word = |word: &str| (Utf32String::from(word), unaccented(word));
        let normalized_query = normalized(text);
        for word in normalized_query.split_whitespace() {
            let mut start = 0;
            let mut previous = ' ';
            for (i, current) in word.char_indices() {
                if (previous.is_ascii_alphabetic() && current.to_pinyin().is_some())
                    || (current.is_ascii_alphabetic() && previous.to_pinyin().is_some())
                {
                    words.push(push_word(&word[start..i]));
                    start = i;
                }
                previous = current;
            }
            words.push(push_word(&word[start..]));
        }
        let mut matcher = Matcher::default();
        matcher.config.normalize = false;
        matcher.config.prefer_prefix = true;
        Self {
            text: text.to_lowercase(),
            phrase: (words.len() > 1).then(|| {
                normalized_query
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .into()
            }),
            binding: binding_key(text),
            words,
            matcher,
        }
    }

    pub fn score(&mut self, terms: &Terms) -> Option<i64> {
        if self.words.is_empty() {
            return None;
        }
        let score = self.words.iter().try_fold(0, |sum, (word, folded)| {
            let score =
                Self::score_word(&mut self.matcher, terms, word.slice(..)).or_else(|| {
                    Self::score_word(&mut self.matcher, terms, folded.as_ref()?.slice(..))
                        .map(|score| score - 80)
                })?;
            Some(sum + score)
        })?;
        Some(score + self.phrase_bonus(terms))
    }

    // Retain mixed-script and fuzzy matches, but favor a contiguous literal
    // over separated words, then words in order over a reversed title. Both
    // steps exceed the 40-point advantage of an individual prefix match.
    fn phrase_bonus(&self, terms: &Terms) -> i64 {
        let Some(phrase) = &self.phrase else { return 0 };
        if literal_position(terms.title.slice(..), phrase.slice(..)).is_some() {
            return 160;
        }
        let mut cursor = 0;
        for (word, _) in &self.words {
            let Some(pos) = literal_position(terms.title.slice(cursor..), word.slice(..)) else {
                return 0;
            };
            cursor += pos + word.len();
        }
        80
    }

    fn score_word(matcher: &mut Matcher, terms: &Terms, needle: Utf32Str<'_>) -> Option<i64> {
        let title = terms.title.slice(..);
        let forms = terms.alternatives.iter().map(|s| s.slice(..));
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

fn literal_position(haystack: Utf32Str<'_>, needle: Utf32Str<'_>) -> Option<usize> {
    match (haystack, needle) {
        (Utf32Str::Ascii(h), Utf32Str::Ascii(n)) => h.windows(n.len()).position(|s| s == n),
        (Utf32Str::Unicode(h), Utf32Str::Unicode(n)) => h.windows(n.len()).position(|s| s == n),
        (Utf32Str::Unicode(h), Utf32Str::Ascii(n)) => h
            .windows(n.len())
            .position(|s| s.iter().copied().eq(n.iter().copied().map(char::from))),
        (Utf32Str::Ascii(h), Utf32Str::Unicode(n)) => h
            .windows(n.len())
            .position(|s| s.iter().copied().map(char::from).eq(n.iter().copied())),
    }
}

fn literal(haystack: Utf32Str<'_>, needle: Utf32Str<'_>) -> Option<i64> {
    let pos = literal_position(haystack, needle)?;
    let bonus = if needle.len() == haystack.len() {
        240
    } else if pos == 0 {
        100
    } else {
        60
    };
    Some(bonus + needle.len() as i64 * 24)
}
