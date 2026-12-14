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

pub(crate) fn supports_v2(spec: &ModelSpec) -> bool {
    spec.stateful()
        && spec.navigation()
        && matches!(spec.sha256.as_str(), N16_SHA | KR_V5_SHA | KR_V8_SHA)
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
        N16_SHA => "n16",
        _ => return Ok(None),
    }
    .to_owned();
    let (name, url) = match key.as_str() {
        "default" => return Ok(None),
        "n16" => ("N16 Nav", "https://upload.shind0.synology.me/models/comma4-big-nav-n16-96244b1f/big_driving_supercombo.onnx"),
        "n16-kr-v5" => ("N16 KR v5", ""),
        "n16-kr-v8" => ("N16 KR v8", ""),
        _ => return Err(Error::Contract("unknown Orin model preference")),
    };
    let mut spec = ModelSpec::parse(include_bytes!("../data/n16.json"))?;
    spec.sha256 = match key.as_str() {
        "n16-kr-v5" => KR_V5_SHA.into(),
        "n16-kr-v8" => KR_V8_SHA.into(),
        _ => spec.sha256,
    };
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
        for (key, sha) in [
            ("n16", N16_SHA),
            ("n16-kr-v5", KR_V5_SHA),
            ("n16-kr-v8", KR_V8_SHA),
        ] {
            save(cache, key).unwrap();
            let pick = resolve(cache).unwrap().unwrap();
            assert_eq!(pick.spec.sha256, sha);
            assert_eq!(pick.spec.packed_count(Version::V2).unwrap(), 59);
            assert_eq!(pick.spec.packed_count(Version::V3).unwrap(), 59);
            assert!(save(cache, "unknown").is_err());
            assert_eq!(read(cache).unwrap(), key);
        }
        save(cache, "default").unwrap();
        assert!(resolve(cache).unwrap().is_none());
    }
}
