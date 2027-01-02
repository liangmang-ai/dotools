//! Launcher colors. Button treatments use fixed high-contrast pairs on both
//! backgrounds. Surfaces and text follow the selected theme mode or window appearance.
use gpui::WindowAppearance;

/// User-selectable launcher theme preference (persisted in SQLite `host_settings`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LauncherThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

impl LauncherThemeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::System,
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::System => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::System,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Light => "浅色",
            Self::Dark => "深色",
        }
    }

    pub fn is_light(self, appearance: WindowAppearance) -> bool {
        match self {
            Self::Light => true,
            Self::Dark => false,
            Self::System => matches!(
                appearance,
                WindowAppearance::Light | WindowAppearance::VibrantLight
            ),
        }
    }
}

pub(crate) const BLUE: u32 = 0x2563eb;
pub(crate) const ON_BUTTON: u32 = 0xffffff;
pub(crate) const APPROVE: u32 = 0x15803d;
pub(crate) const REJECT: u32 = 0x991b1b;
pub(crate) const DANGER_BUTTON: u32 = 0x7f1d1d;
pub(crate) const DANGER_TEXT: u32 = 0xfecaca;
pub(crate) const BUTTON: u32 = 0x27486c;
pub(crate) const NEUTRAL_BUTTON: u32 = 0x374151;
pub(crate) const SAFE_MODE: u32 = 0x92400e;
pub(crate) const WARNING_BUTTON: u32 = 0xb45309;
pub(crate) const ON_WARNING: u32 = 0xfef3c7;
pub(crate) const POSITIVE_BUTTON: u32 = 0x14532d;
pub(crate) const ON_POSITIVE: u32 = 0x86efac;
pub(crate) const FOCUS_BORDER: u32 = 0x3b82f6;

#[derive(Clone, Copy)]
pub(crate) struct Palette {
    pub(crate) canvas: u32,
    pub(crate) card: u32,
    pub(crate) panel: u32,
    pub(crate) field: u32,
    pub(crate) footer: u32,
    pub(crate) tab: u32,
    pub(crate) selected: u32,
    pub(crate) highlight: u32,
    pub(crate) chip: u32,
    pub(crate) border: u32,
    pub(crate) primary: u32,
    pub(crate) secondary: u32,
    pub(crate) accent: u32,
    pub(crate) warning: u32,
    pub(crate) danger: u32,
    pub(crate) success: u32,
    pub(crate) selection: u32,
    pub(crate) caret: u32,
}
impl Palette {
    pub(crate) fn for_mode(mode: LauncherThemeMode, appearance: WindowAppearance) -> Self {
        let effective = match mode {
            LauncherThemeMode::System => appearance,
            LauncherThemeMode::Light => WindowAppearance::Light,
            LauncherThemeMode::Dark => WindowAppearance::Dark,
        };
        Self::for_appearance(effective)
    }

    pub(crate) fn for_appearance(appearance: WindowAppearance) -> Self {
        match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self {
                canvas: 0x16181d,
                card: 0x1c2028,
                panel: 0x1e222a,
                field: 0x252c39,
                footer: 0x121419,
                tab: 0x2d3748,
                selected: 0x263145,
                highlight: 0x294a74,
                chip: 0x272d38,
                border: 0x262b36,
                primary: 0xf9fafb,
                secondary: 0xbfc9d8,
                accent: 0x93c5fd,
                warning: 0xfbbf24,
                danger: 0xfca5a5,
                success: 0x4ade80,
                selection: 0x254a86,
                caret: 0x4f8cff,
            },
            WindowAppearance::Light | WindowAppearance::VibrantLight => Self {
                canvas: 0xffffff,
                card: 0xf5f7fb,
                panel: 0xf1f5f9,
                field: 0xeaf0f6,
                footer: 0xf8fafc,
                tab: 0xdbeafe,
                selected: 0xe0efff,
                highlight: 0xcfe5ff,
                chip: 0xe2e8f0,
                border: 0xcbd5e1,
                primary: 0x111827,
                secondary: 0x374151,
                accent: 0x17478c,
                warning: 0x854310,
                danger: 0x8c1c1c,
                success: 0x166534,
                selection: 0xbfdbfe,
                caret: 0x1d4ed8,
            },
        }
    }
}
#[test]
fn text_meets_normal_size_contrast_on_selected_rows_and_buttons() {
    fn luminance(rgb: u32) -> f64 {
        let channel = |shift: u32| {
            let value = f64::from((rgb >> shift) & 255) / 255.;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
    }
    use gpui::WindowAppearance::*;
    for appearance in [Light, VibrantLight, Dark, VibrantDark] {
        let theme = Palette::for_appearance(appearance);
        for (text, background) in [
            (theme.primary, theme.canvas),
            (theme.secondary, theme.canvas),
            (theme.secondary, theme.selected),
            (theme.secondary, theme.highlight),
            (theme.secondary, theme.card),
            (theme.secondary, theme.chip),
            (theme.accent, theme.tab),
            (theme.warning, theme.card),
            (theme.danger, theme.highlight),
            (theme.primary, theme.selection),
            (ON_BUTTON, APPROVE),
            (ON_BUTTON, REJECT),
            (ON_BUTTON, BLUE),
        ] {
            assert!(
                (luminance(text).max(luminance(background)) + 0.05)
                    / (luminance(text).min(luminance(background)) + 0.05)
                    >= 4.5,
                "{text:x} on {background:x}"
            );
        }
    }
}
