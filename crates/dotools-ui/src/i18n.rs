//! One preference per desktop process. Background operations also format local feedback.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Language {
    System,
    Chinese,
    English,
}

impl Language {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Chinese => "zh-CN",
            Self::English => "en-US",
        }
    }

    fn resolve(self, locale: Option<&str>) -> bool {
        match self {
            Self::English => true,
            Self::Chinese => false,
            Self::System => !locale
                .unwrap_or("zh")
                .split(['-', '_'])
                .next()
                .is_some_and(|tag| tag.eq_ignore_ascii_case("zh")),
        }
    }
}

#[cfg(not(test))]
static ENGLISH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// GPUI tests run different simulated desktops in parallel.
#[cfg(test)]
thread_local! {static ENGLISH: std::cell::Cell<bool> = const {std::cell::Cell::new(false)};}

pub(crate) fn english() -> bool {
    #[cfg(not(test))]
    {
        ENGLISH.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(test)]
    {
        ENGLISH.get()
    }
}

pub(crate) fn apply(mode: Language) {
    let english = mode.resolve(sys_locale::get_locale().as_deref());
    #[cfg(not(test))]
    ENGLISH.store(english, std::sync::atomic::Ordering::Relaxed);
    #[cfg(test)]
    ENGLISH.set(english);
}

pub(crate) fn saved(service: &dotools_core::AppService) -> Language {
    match service
        .launcher_language_ui()
        .unwrap_or_default()
        .as_deref()
    {
        Some("zh-CN") => Language::Chinese,
        Some("en-US") => Language::English,
        _ => Language::System,
    }
}

pub(crate) fn load(service: &dotools_core::AppService) {
    apply(saved(service));
}

#[test]
fn follows_the_system_only_when_requested() {
    for locale in ["zh-CN", "ZH_hans_CN", "zh-TW", "zh"] {
        assert!(!Language::System.resolve(Some(locale)));
        assert!(Language::English.resolve(Some(locale)));
    }
    assert!(Language::System.resolve(Some("en-GB")));
    assert!(!Language::Chinese.resolve(Some("en-US")));
    assert!(!Language::System.resolve(None));
}
