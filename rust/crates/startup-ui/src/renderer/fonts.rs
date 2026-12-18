use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FontSpec {
    pub size: i32,
    pub padding: i32,
    pub fill: Option<&'static str>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct FontCoverage {
    codepoints: Vec<u32>,
    ascii_printable: bool,
}

impl FontCoverage {
    pub(super) fn from_codepoints(codepoints: impl IntoIterator<Item = i32>) -> Self {
        let mut values: Vec<u32> = codepoints
            .into_iter()
            .filter_map(|cp| u32::try_from(cp).ok())
            .collect();
        values.sort_unstable();
        values.dedup();
        let ascii_printable = (32u32..127).all(|cp| values.binary_search(&cp).is_ok());
        Self {
            codepoints: values,
            ascii_printable,
        }
    }

    pub(super) fn supports_text(&self, text: &str) -> bool {
        if self.ascii_printable
            && text
                .bytes()
                .all(|b| matches!(b, b'\n' | b'\r' | b'\t' | 0x20..=0x7e))
        {
            return true;
        }
        text.chars().all(|c| {
            matches!(c, '\n' | '\r' | '\t') || self.codepoints.binary_search(&(c as u32)).is_ok()
        })
    }
}

pub(super) fn font_names(big: bool, spinner: bool) -> &'static [&'static str] {
    match (big, spinner) {
        (false, true) => &["WantedSans-SemiBold"],
        (false, false) => &["WantedSans-SemiBold", "WantedSans-KR-SemiBold", "unifont"],
        (true, true) => &["Inter-Regular", "Pretendard-SemiBold"],
        (true, false) => &[
            "Inter-Regular",
            "Inter-Medium",
            "Inter-Bold",
            "Inter-SemiBold",
            "Pretendard-SemiBold",
            "unifont",
            "KaiGenGothicKR-Bold",
        ],
    }
}

pub(super) fn font_spec(name: &str) -> FontSpec {
    match name {
        "unifont" => FontSpec {
            size: 16,
            padding: 4,
            fill: None,
        },
        "WantedSans-SemiBold" => FontSpec {
            size: 200,
            padding: 6,
            fill: Some("Pretendard-SemiBold.ttf"),
        },
        "WantedSans-KR-SemiBold" => FontSpec {
            size: 48,
            padding: 2,
            fill: Some("Pretendard-SemiBold.ttf"),
        },
        "KaiGenGothicKR-Bold" => FontSpec {
            size: 48,
            padding: 2,
            fill: None,
        },
        _ => FontSpec {
            size: 200,
            padding: 6,
            fill: None,
        },
    }
}

impl Renderer {
    pub fn set_language(&mut self, language: &str) {
        self.fallback = matches!(language, "th" | "zh-CHT" | "zh-CHS" | "ko" | "ja");
    }

    pub fn font_for_text(&self, font: Font, text: &str) -> Font {
        if !self.config.big {
            return select_c4_font(
                font,
                text,
                self.korean.is_some(),
                self.fonts.contains_key("unifont"),
                |candidate, sample| {
                    let id = self.font_id(candidate);
                    self.coverage
                        .get(&id)
                        .is_some_and(|cov| cov.supports_text(sample))
                },
            );
        }
        select_big_font(font, self.fallback, self.display.is_some(), text)
    }

    pub(super) fn font_id_for_text(&self, font: Font, text: &str) -> u32 {
        self.font_id(self.font_for_text(font, text))
    }

    pub(super) fn font_id(&self, font: Font) -> u32 {
        if !self.config.big {
            return match font {
                Font::Korean => self.korean.unwrap_or(self.normal),
                Font::Unifont => self.fonts.get("unifont").copied().unwrap_or(self.normal),
                Font::Normal
                | Font::NormalRaw
                | Font::Medium
                | Font::Pretendard
                | Font::Display
                | Font::Bold
                | Font::SemiBold
                | Font::SemiBoldRaw
                | Font::Regular => self.normal,
            };
        }
        match font {
            Font::NormalRaw => self.normal,
            Font::SemiBoldRaw => self
                .fonts
                .get("Inter-SemiBold")
                .copied()
                .unwrap_or(self.normal),
            Font::Unifont => self.fonts.get("unifont").copied().unwrap_or(self.normal),
            Font::Display | Font::Korean => self.display.unwrap_or(self.normal),
            Font::Normal => {
                if self.fallback {
                    self.display.unwrap_or(self.normal)
                } else {
                    self.normal
                }
            }
            Font::Medium => {
                if self.fallback {
                    self.display.unwrap_or(self.medium)
                } else {
                    self.medium
                }
            }
            Font::Pretendard => {
                if self.fallback {
                    self.display.unwrap_or(self.pretendard)
                } else {
                    self.pretendard
                }
            }
            Font::Bold | Font::SemiBold | Font::Regular => {
                let name = match font {
                    Font::Bold => "Inter-Bold",
                    Font::SemiBold => "Inter-SemiBold",
                    _ => "Inter-Regular",
                };
                let id = self.fonts.get(name).copied().unwrap_or(self.normal);
                if self.fallback {
                    self.display.unwrap_or(id)
                } else {
                    id
                }
            }
        }
    }
}

/// Mirror `WIP-FR` `application.py:font_fallback` for C4 (`not BIG_UI`):
/// keep Latin/digits on 200px `WantedSans-SemiBold`, route Korean/CJK strings
/// through 48px `WantedSans-KR-SemiBold`, and fall back to 16px `unifont`
/// only when glyphs are absent from both Wanted Sans atlases.
fn select_c4_font(
    font: Font,
    text: &str,
    has_korean: bool,
    has_unifont: bool,
    supports: impl Fn(Font, &str) -> bool,
) -> Font {
    if text.is_empty() || matches!(font, Font::NormalRaw | Font::SemiBoldRaw) {
        return font;
    }
    let mut candidates = [None; 3];
    let mut count = 0;
    let mut push_unique = |candidate: Font| {
        if !candidates[..count].contains(&Some(candidate)) {
            candidates[count] = Some(candidate);
            count += 1;
        }
    };
    push_unique(font);
    if has_korean {
        push_unique(Font::Korean);
    }
    if has_unifont {
        push_unique(Font::Unifont);
    }
    for candidate in candidates[..count].iter().flatten().copied() {
        if supports(candidate, text) {
            return candidate;
        }
    }
    let (stripped, emoji_count) = crate::text::strip_emoji(text);
    if emoji_count > 0 {
        for candidate in candidates[..count].iter().flatten().copied() {
            if supports(candidate, &stripped) {
                return candidate;
            }
        }
    }
    font
}

fn select_big_font(font: Font, locale: bool, has_display: bool, text: &str) -> Font {
    if !matches!(font, Font::NormalRaw | Font::SemiBoldRaw | Font::Unifont)
        && use_display(locale, has_display, text)
    {
        Font::Display
    } else {
        font
    }
}

pub(super) fn resolve_font(root: &Path, name: &str) -> PathBuf {
    let path = root.join(format!("{name}.fnt"));
    if path.exists() {
        return path;
    }
    if name.starts_with("WantedSans-") {
        let wanted = root.join("wanted").join("WantedSans-SemiBold.ttf");
        if wanted.exists() {
            eprintln!(
                "Font atlas missing, loading source font instead: {}",
                wanted.display()
            );
            return wanted;
        }
        return path;
    }
    for extension in ["ttf", "otf"] {
        let source = root.join(format!("{name}.{extension}"));
        if source.exists() {
            eprintln!(
                "Font atlas missing, loading source font instead: {}",
                source.display()
            );
            return source;
        }
    }
    path
}

pub(super) fn font_points(name: &str) -> Vec<i32> {
    let mut points: Vec<_> = (32..127).collect();
    points.extend(
        "–‑✓×°§•·X⚙✕◀▶✔⌫⇧␣○●↳çêüñ–‑✓×°§•€£¥"
            .chars()
            .map(|c| c as i32),
    );
    if matches!(name, "WantedSans-KR-SemiBold" | "unifont" | "KaiGenGothicKR-Bold") {
        points.extend(0xAC00..0xD7A4);
        points.extend(0x1100..0x1200);
        points.extend(0x3130..0x3190);
    }
    if matches!(name, "unifont" | "KaiGenGothicKR-Bold") {
        points.extend(0x4E00..0xA000);
        points.extend(0x3400..0x4DC0);
    }
    points.sort_unstable();
    points.dedup();
    points
}

fn use_display(locale: bool, available: bool, text: &str) -> bool {
    available
        && (locale
            || text
                .chars()
                .any(|c| matches!(c, '\u{1100}'..='\u{11ff}' | '\u{3130}'..='\u{318f}' | '\u{ac00}'..='\u{d7a3}')))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c4_coverage(font: Font) -> FontCoverage {
        let mut latin: Vec<i32> = (32..127).collect();
        latin.extend("–‑✓×°§•✕◀▶✔⌫⇧␣○●↳çêüñé€£¥".chars().map(|c| c as i32));
        let mut korean = latin.clone();
        korean.extend(0xAC00..0xD7A4);
        korean.extend(0x3130..0x3190);
        let mut unifont = korean.clone();
        unifont.extend(0x1100..0x1200);
        unifont.extend("⚙中文".chars().map(|c| c as i32));
        match font {
            Font::Korean => FontCoverage::from_codepoints(korean),
            Font::Unifont => FontCoverage::from_codepoints(unifont),
            _ => FontCoverage::from_codepoints(latin),
        }
    }

    #[test]
    fn c4_and_big_ui_font_sets_match_wip_fr() {
        assert_eq!(
            font_names(false, false),
            &["WantedSans-SemiBold", "WantedSans-KR-SemiBold", "unifont"]
        );
        assert_eq!(font_names(false, true), &["WantedSans-SemiBold"]);
        assert_eq!(
            font_names(true, true),
            &["Inter-Regular", "Pretendard-SemiBold"]
        );
        assert!(font_names(true, false).contains(&"KaiGenGothicKR-Bold"));
        assert!(font_names(true, false).contains(&"Inter-Regular"));
    }

    #[test]
    fn c4_coverage_fallback_keeps_latin_sharp_and_routes_korean_and_unifont() {
        let pick = |font: Font, text: &str| {
            select_c4_font(font, text, true, true, |cand, sample| {
                c4_coverage(cand).supports_text(sample)
            })
        };
        assert_eq!(pick(Font::Normal, "100 MAX 00:00"), Font::Normal);
        assert_eq!(pick(Font::Bold, "Café 35°"), Font::Bold);
        assert_eq!(pick(Font::Normal, "안녕하세요"), Font::Korean);
        assert_eq!(pick(Font::Bold, "Wi\u{2011}Fi 네트워크"), Font::Korean);
        assert_eq!(pick(Font::Normal, "정지합니다\n전방 신호 감지됨."), Font::Korean);
        assert_eq!(pick(Font::Normal, "AB🙂한글"), Font::Korean);
        assert_eq!(pick(Font::Normal, "🙂"), Font::Normal);
        assert_eq!(pick(Font::Normal, "설정 ⚙"), Font::Unifont);
        assert_eq!(pick(Font::Normal, "\u{1100}\u{1161}"), Font::Unifont);
        assert_eq!(pick(Font::Normal, "中文"), Font::Unifont);
        // Wrapped/elided fragments of an already-resolved Korean label stay on Korean.
        assert_eq!(pick(Font::Korean, "AB"), Font::Korean);
        assert_eq!(pick(Font::Korean, "..."), Font::Korean);
    }

    #[test]
    fn big_ui_fallback_keeps_explicit_unifont_and_routes_korean_to_display() {
        assert_eq!(select_big_font(Font::Normal, true, true, "hello"), Font::Display);
        assert_eq!(select_big_font(Font::Normal, false, true, "한글"), Font::Display);
        assert_eq!(select_big_font(Font::Normal, false, true, "hello"), Font::Normal);
        assert_eq!(select_big_font(Font::Unifont, true, true, "ไทย"), Font::Unifont);
        assert_eq!(select_big_font(Font::SemiBoldRaw, true, true, "ssikssik"), Font::SemiBoldRaw);
    }

    #[test]
    fn resolve_font_falls_back_wanted_atlases_to_wanted_subdir_ttf() {
        let dir = tempfile::tempdir().unwrap();
        let wanted_dir = dir.path().join("wanted");
        std::fs::create_dir_all(&wanted_dir).unwrap();
        let source = wanted_dir.join("WantedSans-SemiBold.ttf");
        std::fs::write(&source, b"ttf").unwrap();
        for name in ["WantedSans-SemiBold", "WantedSans-KR-SemiBold"] {
            assert_eq!(resolve_font(dir.path(), name), source);
        }
        let atlas = dir.path().join("WantedSans-KR-SemiBold.fnt");
        std::fs::write(&atlas, b"fnt").unwrap();
        assert_eq!(resolve_font(dir.path(), "WantedSans-KR-SemiBold"), atlas);
    }

    #[test]
    fn wanted_korean_codepoints_include_hangul_without_full_hanzi_bloat() {
        let kr = font_points("WantedSans-KR-SemiBold");
        assert!(kr.contains(&0xAC00));
        assert!(kr.contains(&0xD7A3));
        assert!(kr.contains(&0x2011));
        assert!(kr.contains(&0x00B7));
        assert!(!kr.contains(&0x4E00));
        assert!(kr.len() < 12_000, "unexpected codepoint count: {}", kr.len());
        let uni = font_points("unifont");
        assert!(uni.contains(&0x4E00));
        assert!(font_points("WantedSans-SemiBold").contains(&0x00B7));
    }
}
