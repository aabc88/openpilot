use crate::Error;
use openpilot_logging::producer::Logger;
use openpilot_params::{metadata, Params};

pub fn integer(params: &Params, key: &str) -> Result<i32, Error> {
    let bytes = match params.get(key) {
        Ok(value) => value.unwrap_or_default(),
        Err(openpilot_params::Error::Io(_)) => Vec::new(),
        Err(error) => return Err(error.into()),
    };
    Ok(openpilot_beepd::integer(&bytes)?)
}
fn string(params: &Params, key: &str, logger: &mut Logger) -> Result<String, Error> {
    Ok(
        openpilot_params_typed::get_string(params, key, logger)?.unwrap_or_else(|| {
            metadata(key)
                .and_then(|info| info.default)
                .unwrap_or("")
                .into()
        }),
    )
}
pub fn language(params: &Params, logger: &mut Logger) -> Result<String, Error> {
    let sound = string(params, "SoundLanguageSetting", logger)?
        .trim()
        .to_owned();
    if !sound.is_empty() && !sound.eq_ignore_ascii_case("auto") {
        return Ok(sound);
    }
    let language = string(params, "LanguageSetting", logger)?.trim().to_owned();
    Ok(if language.is_empty() {
        "en".into()
    } else {
        language
    })
}
pub fn directory(language: &str) -> &'static str {
    let normalized = language.trim().replace('_', "-").to_lowercase();
    let normalized = normalized.strip_prefix("main-").unwrap_or(&normalized);
    if normalized == "ko" || normalized.starts_with("ko-") {
        "sounds"
    } else if normalized.starts_with("zh") {
        "sounds_chs"
    } else {
        "sounds_eng"
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub language: String,
    pub tts: Option<&'static str>,
    pub chime: Option<&'static str>,
}

impl Selection {
    pub fn read(params: &Params, logger: &mut Logger) -> Result<Self, Error> {
        Ok(Self::new(
            language(params, logger)?,
            integer(params, "SoundTtsPack").unwrap_or_default(),
            integer(params, "SoundChimePack").unwrap_or_default(),
        ))
    }

    pub fn new(language: String, tts: i32, chime: i32) -> Self {
        Self {
            language,
            tts: match tts {
                1 => Some("sounds_tts_clova"),
                2 => Some("sounds_tts_gemini"),
                _ => None,
            },
            chime: match chime {
                1 => Some("sounds_chime_v1"),
                2 => Some("sounds_chime_v2"),
                3 => Some("sounds_chime_tesla"),
                4 => Some("sounds_chime_cadillac"),
                5 => Some("sounds_chime_apple"),
                _ => None,
            },
        }
    }

    pub fn changed(&self, old: &Self, filename: &str) -> bool {
        directory(&self.language) != directory(&old.language)
            || self.override_dir(filename) != old.override_dir(filename)
    }

    pub fn override_dir(&self, filename: &str) -> Option<&'static str> {
        match filename {
            "prompt_distracted.wav" | "warning_soft.wav" | "warning_immediate.wav" => None,
            "engage.wav"
            | "disengage.wav"
            | "engage_tizi.wav"
            | "disengage_tizi.wav"
            | "refuse.wav"
            | "prompt.wav"
            | "tici_engaged.wav"
            | "tici_disengaged.wav"
            | "reverse_gear.wav" => self.chime,
            _ if directory(&self.language) == "sounds" => self.tts,
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chime_switch_keeps_voice_and_original_warnings() {
        let old = Selection::new("ko".into(), 2, 1);
        let new = Selection::new("main_ko".into(), 2, 2);
        assert!(new.changed(&old, "engage.wav"));
        assert!(!new.changed(&old, "audio_lane_change.wav"));
        assert!(!new.changed(&old, "warning_immediate.wav"));
        assert!(Selection::new("en".into(), 2, 2).changed(&new, "warning_soft.wav"));
    }

    #[test]
    fn voice_is_korean_only_and_chimes_never_replace_urgent_warnings() {
        let ko = Selection::new("main_ko".into(), 2, 5);
        let en = Selection::new("en".into(), 2, 5);
        assert_eq!(
            ko.override_dir("audio_lane_change.wav"),
            Some("sounds_tts_gemini")
        );
        assert_eq!(en.override_dir("audio_lane_change.wav"), None);
        assert_eq!(en.override_dir("prompt.wav"), Some("sounds_chime_apple"));
        for file in [
            "prompt_distracted.wav",
            "warning_soft.wav",
            "warning_immediate.wav",
        ] {
            assert_eq!(ko.override_dir(file), None);
        }
        let invalid = Selection::new("ko".into(), -1, 99);
        assert_eq!(invalid.override_dir("prompt.wav"), None);
        assert_eq!(invalid.override_dir("audio_1.wav"), None);
    }
}
