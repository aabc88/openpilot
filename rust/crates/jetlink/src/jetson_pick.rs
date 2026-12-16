//! A separate Orin preference: never sent in an Android/Mac HELLO.
use crate::{app_pick::AppPick, model_spec::ModelSpec, Error};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
};

const FILE: &str = "orin-model";
pub const N16_SHA: &str = "01effc679eb46d6036ce0302673a87fe2dcfcc95a679daeeb929679e53c3647a";
pub const KR_V5_SHA: &str = "479ab23e959685058272f45bc2b87ff3b2314f92f712ef87a5a8fae2782456c5";
pub const KR_V8_SHA: &str = "82c9330e32bee3909aff9bd34461c51c2b2b4f5434ec06721b2b3b6332a4392e";

pub const T6W5_SHA: &str = "2cfe2d7873b56a2b7b53b594a9d14fe51afffccdedf6a63dc566c6a25c7f219a";

// Match DrivingModels.selected_model. These three ONNX exports are prepared
// on the comma, not by the public model resolver on the Jetson.
pub fn server_fetch(sha: &str) -> bool {
    const ETCW: &str = "613f7910e59f3053c98a8656da8fe65b0a82d203f744e9926f2033b31c662d4a";
    const BEHAVIOR: &str = "8850f52401a6a70d0e4666dc0f2040d25fb1c331c87971bd7d659569406b9061";
    !matches!(sha, ETCW | BEHAVIOR | T6W5_SHA)
        && openpilot_ssikssik::MODELS.iter().any(|item| item.0 == sha)
}

pub(crate) fn supports_v2(spec: &ModelSpec) -> bool {
    spec.stateful()
        && spec.navigation()
        && matches!(
            spec.sha256.as_str(),
            N16_SHA | KR_V5_SHA | KR_V8_SHA | T6W5_SHA
        )
}

pub fn read(cache: &Path) -> std::io::Result<String> {
    match fs::read_to_string(cache.join(FILE)) {
        Ok(value) => Ok(value),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok("default".into()),
        Err(e) => Err(e),
    }
}

pub fn save(cache: &Path, key: &str) -> std::io::Result<()> {
    if openpilot_ssikssik::model(key).is_none() {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "unknown Orin model",
        ));
    }
    fs::create_dir_all(cache)?;
    let mut file = tempfile::NamedTempFile::new_in(cache)?;
    file.write_all(key.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(cache.join(FILE))?;
    Ok(())
}

/// A real device reads only the live manager slot. Cached preferences
/// are for isolated desktop peers without a vehicle Params store.
pub fn requested(cache: &Path) -> Result<Option<openpilot_ssikssik::Model>, Error> {
    if Path::new("/TICI").is_file() {
        let p = openpilot_params::Params::for_runtime()
            .map_err(|_| Error::Contract("Orin params unavailable"))?;
        return openpilot_ssikssik::selected(&p)
            .map_err(|_| Error::Contract("Orin selection unavailable"))?
            .map(Some)
            .ok_or(Error::Contract("unknown Orin selection"));
    }
    let key = read(cache)?;
    if key == "default" {
        return Ok(None);
    }
    openpilot_ssikssik::model(&key)
        .map(Some)
        .ok_or(Error::Contract("unknown Orin model preference"))
}

pub fn resolve(cache: &Path) -> Result<Option<AppPick>, Error> {
    let Some((sha, _, _)) = requested(cache)? else {
        return Ok(None);
    };
    navigation_pick(sha)
}
pub fn navigation_pick(sha: &str) -> Result<Option<AppPick>, Error> {
    let key = match sha {
        KR_V5_SHA => "n16-kr-v5",
        KR_V8_SHA => "n16-kr-v8",
        T6W5_SHA => "n16-kr-t6w5",
        N16_SHA => "n16",
        _ => return Ok(None),
    }
    .to_owned();
    let (name, url) = match key.as_str() {
        "default" => return Ok(None),
        "n16" => ("N16 Nav", "https://upload.shind0.synology.me/models/comma4-big-nav-n16-96244b1f/big_driving_supercombo.onnx"),
        "n16-kr-v5" => ("N16 KR v5", "https://lunabox.myqnapcloud.com/share.cgi?ssid=ec8b9abb6b5d427b9989c723c326d71e&fid=ec8b9abb6b5d427b9989c723c326d71e&open=normal&ep="),
        "n16-kr-v8" => ("N16 KR v8", "https://lunabox.myqnapcloud.com/share.cgi?ssid=457bbc977e3342c3bb6688927c638312&fid=457bbc977e3342c3bb6688927c638312&open=normal&ep="),
        "n16-kr-t6w5" => ("N16 KR T6w5 (v9)", "https://lunabox.myqnapcloud.com/share.cgi?ssid=a23dac96ecbe45f5b3a3d7dbb420dd3f&fid=a23dac96ecbe45f5b3a3d7dbb420dd3f&open=normal&ep="),
        _ => return Err(Error::Contract("unknown Orin model preference")),
    };
    let mut spec = ModelSpec::parse(include_bytes!("../data/n16.json"))?;
    spec.sha256 = sha.into();
    if sha == T6W5_SHA {
        // The T6w5 export keeps the N16 checkpoint and appends 17 auxiliary outputs.
        spec.nbytes = 817_151_022;
        spec.output_shapes.insert("outputs".into(), vec![1, 18_597]);
        spec.output_slices
            .insert("noo_aux".into(), vec![Some(18_580), Some(18_597)]);
        spec.validate()?;
    }
    Ok(Some(AppPick {
        model: key,
        name: name.into(),
        url: url.into(),
        at: 1.,
        spec,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Version;

    #[test]
    fn ssikssik_n16_models_keep_separate_engine_ids() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path();
        assert!(resolve(cache).unwrap().is_none());
        let mut urls = std::collections::BTreeSet::new();
        for (key, sha) in [
            ("n16", N16_SHA),
            ("n16-kr-v5", KR_V5_SHA),
            ("n16-kr-v8", KR_V8_SHA),
            ("n16-kr-t6w5", T6W5_SHA),
        ] {
            save(cache, key).unwrap();
            let pick = resolve(cache).unwrap().unwrap();
            assert_eq!(pick.spec.sha256, sha);
            assert_eq!(
                openpilot_ssikssik::model(key),
                Some((sha, pick.name.as_str(), pick.spec.nbytes))
            );
            assert!(pick.url.starts_with("https://"), "{key}: {}", pick.url);
            assert!(urls.insert(pick.url.clone()), "duplicate URL for {key}");
            if sha == KR_V5_SHA {
                assert!(pick.url.contains("ssid=ec8b9abb6b5d427b9989c723c326d71e"));
            } else if sha == KR_V8_SHA {
                assert!(pick.url.contains("ssid=457bbc977e3342c3bb6688927c638312"));
            } else if sha == T6W5_SHA {
                assert_eq!(pick.spec.output_count().unwrap(), 18_597);
                assert_eq!(pick.spec.range("noo_aux").unwrap(), [18_580, 18_597]);
                assert!(pick.url.starts_with("https://lunabox.myqnapcloud.com/"));
            }
            if sha != T6W5_SHA {
                assert_eq!(pick.spec.output_count().unwrap(), 18_580);
            }
            assert_eq!(pick.spec.packed_count(Version::V2).unwrap(), 59);
            assert_eq!(pick.spec.packed_count(Version::V3).unwrap(), 59);
            assert!(save(cache, "unknown").is_err());
            assert_eq!(read(cache).unwrap(), key);
        }
        assert_eq!(urls.len(), 4);
        save(cache, "default").unwrap();
        assert!(resolve(cache).unwrap().is_none());
    }
}
