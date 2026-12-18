use super::{settings::Packs, toggle::MainToggle, Button, Settings};
use crate::Value;
use num_bigint::{BigInt, BigUint};

pub struct Input<'a> {
    pub now: f64,
    pub received: f64,
    pub enabled: bool,
    pub alert: u16,
    pub valid: bool,
    pub updated: bool,
    pub countdown: i32,
    pub countdown_valid: bool,
    pub countdown_updated: bool,
    pub car_valid: bool,
    pub buttons: &'a [Button],
    pub settings: Option<Settings>,
}

#[derive(Clone, PartialEq)]
struct Signature {
    alert: u16,
    countdown: i32,
    prompt_sequence: BigUint,
    settings: Settings,
    directories: (&'static str, &'static str),
    tizi: bool,
}

pub struct Policy {
    toggle: MainToggle,
    pub(super) packs: Packs,
    last: Option<Signature>,
    prompt_sequence: BigUint,
    sequence: BigUint,
    next_param_read: f64,
    settings: Settings,
    emitted_countdown: i32,
    tizi: bool,
}

impl Policy {
    pub fn new(tizi: bool) -> Self {
        Self {
            toggle: MainToggle::new(8),
            packs: Packs::default(),
            last: None,
            prompt_sequence: BigUint::default(),
            sequence: BigUint::default(),
            next_param_read: 0.,
            settings: Settings {
                volume: 1.,
                engage_volume: 1.,
                sound_directory: "sounds_eng",
            },
            emitted_countdown: 100,
            tizi,
        }
    }

    pub fn params_due(&self, now: f64) -> bool {
        now >= self.next_param_read
    }

    pub fn step(&mut self, input: Input<'_>) -> Option<Value> {
        let enabled = input.valid && input.enabled;
        let mut alert = if input.valid { input.alert } else { 0 };
        let missing = input.now - input.received;
        if missing > 5. {
            alert = if enabled && missing < 15. { 5 } else { 0 };
        }
        let countdown = if input.countdown_valid {
            input.countdown
        } else {
            100
        };
        if self.last.is_none() || input.updated || input.countdown_updated {
            self.emitted_countdown = countdown;
        }
        let buttons = if input.car_valid { input.buttons } else { &[] };
        if self.toggle.update(buttons, (enabled, input.now)) {
            self.prompt_sequence += 1_u8;
            alert = 6;
        }
        if self.params_due(input.now) {
            if let Some(settings) = input.settings {
                self.settings = settings;
            }
            self.next_param_read = input.now + 1.;
        }
        let signature = Signature {
            alert,
            countdown: self.emitted_countdown,
            prompt_sequence: self.prompt_sequence.clone(),
            settings: self.settings.clone(),
            directories: self.packs.directories(self.settings.sound_directory),
            tizi: self.tizi,
        };
        if self.last.as_ref() == Some(&signature) {
            return None;
        }
        self.sequence += 1_u8;
        let value = Value::object([
            ("type", Value::text("soundState")),
            (
                "sequence",
                Value::Integer(BigInt::from(self.sequence.clone())),
            ),
            ("alert", Value::integer(signature.alert)),
            ("countdown", Value::integer(signature.countdown)),
            (
                "promptSequence",
                Value::Integer(BigInt::from(signature.prompt_sequence.clone())),
            ),
            ("volume", Value::Float(signature.settings.volume)),
            (
                "engageVolume",
                Value::Float(signature.settings.engage_volume),
            ),
            (
                "soundDirectory",
                Value::text(signature.settings.sound_directory),
            ),
            ("ttsDirectory", Value::text(signature.directories.0)),
            ("chimeDirectory", Value::text(signature.directories.1)),
            ("tizi", Value::Bool(signature.tizi)),
        ]);
        self.last = Some(signature);
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_sound_tracks_effective_packs_independently() {
        let dir = tempfile::tempdir().unwrap();
        let params = openpilot_params::Params::open(dir.path(), "d").unwrap();
        let mut policy = Policy::new(false);
        let mut sequence = 0;
        for (i, (lang, voice, chime, expected)) in [
            ("main_ko", "0", "0", Some(("sounds", "sounds", "sounds"))),
            (
                "main_ko",
                "1",
                "0",
                Some(("sounds", "sounds_tts_clova", "sounds")),
            ),
            ("main_ko", "1", "0", None),
            (
                "main_ko",
                "1",
                "4",
                Some(("sounds", "sounds_tts_clova", "sounds_chime_cadillac")),
            ),
            (
                "en",
                "1",
                "4",
                Some(("sounds_eng", "sounds_eng", "sounds_chime_cadillac")),
            ),
            ("en", "2", "4", None),
            (
                "zh-CHS",
                "2",
                "4",
                Some(("sounds_chs", "sounds_chs", "sounds_chime_cadillac")),
            ),
            (
                "ko",
                "2",
                "4",
                Some(("sounds", "sounds_tts_gemini", "sounds_chime_cadillac")),
            ),
            ("ko", "-1", "99", Some(("sounds", "sounds", "sounds"))),
            (
                "ko",
                "invalid",
                "5",
                Some(("sounds", "sounds", "sounds_chime_apple")),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            params.put("SoundTtsPack", voice.as_bytes()).unwrap();
            params.put("SoundChimePack", chime.as_bytes()).unwrap();
            policy.packs = Packs::read(&params);
            let output = policy.step(Input {
                now: i as f64,
                received: i as f64,
                enabled: false,
                alert: 0,
                valid: false,
                updated: false,
                countdown: 100,
                countdown_valid: false,
                countdown_updated: false,
                car_valid: false,
                buttons: &[],
                settings: Some(Settings::from_values((1., 1.), ("auto", lang))),
            });
            if let Some((base, tts, chime)) = expected {
                let output = output.unwrap();
                sequence += 1;
                assert_eq!(
                    output.get("sequence").int().unwrap(),
                    BigInt::from(sequence)
                );
                assert!(output.get("soundDirectory").text_eq(base));
                assert!(output.get("ttsDirectory").text_eq(tts));
                assert!(output.get("chimeDirectory").text_eq(chime));
            } else {
                assert!(output.is_none());
            }
        }
    }
}
