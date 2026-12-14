//! The ssikssik shell launcher owns OS migration. The Rust candidate must
//! never flash a different slot, edit Git hooks or change SSH settings.
use super::Paths;
use crate::Error;
use std::fs;

pub(super) fn check_platform(paths: &Paths) -> Result<(), Error> {
    let root = &paths.system;
    if !root.join("AGNOS").is_file() {
        return Ok(());
    }
    let model = fs::read_to_string(root.join("sys/firmware/devicetree/base/model"))?;
    let version = fs::read_to_string(root.join("VERSION"))?;
    if matches!(
        model.trim_end_matches(['\0', '\n', '\r']),
        "comma mici" | "mici"
    ) && version.trim() == "20.8"
    {
        return Ok(());
    }
    Err(Error::Configuration(
        "ssikssik Rust requires comma 4 with AGNOS 20.8; use the standard launcher".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssikssik_boot_check_never_replaces_the_os() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let paths = Paths {
            system: root.into(),
            ..Paths::default()
        };
        check_platform(&paths).unwrap();
        fs::write(root.join("AGNOS"), "").unwrap();
        let model = root.join("sys/firmware/devicetree/base/model");
        fs::create_dir_all(model.parent().unwrap()).unwrap();
        fs::write(&model, "comma mici\0").unwrap();
        assert!(check_platform(&paths).is_err());
        fs::write(root.join("VERSION"), "19.8-carrot-bt1").unwrap();
        assert!(check_platform(&paths).is_err());
        fs::write(root.join("VERSION"), "20.8\n").unwrap();
        check_platform(&paths).unwrap();
        fs::write(&model, "comma tici\0").unwrap();
        assert!(check_platform(&paths).is_err());
        assert_eq!(fs::read_to_string(root.join("VERSION")).unwrap(), "20.8\n");
    }
}
