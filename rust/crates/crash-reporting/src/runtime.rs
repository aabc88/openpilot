use crate::{policy::Inputs, Error};
use openpilot_params::Params;
use openpilot_runtime_version::BuildMetadata;
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub enum ParamsSource {
    Runtime,
    Isolated { root: PathBuf, prefix: String },
}
impl ParamsSource {
    pub fn open(&self) -> Result<Params, Error> {
        Ok(match self {
            Self::Runtime => Params::for_runtime()?,
            Self::Isolated { root, prefix } => Params::open(root, prefix)?,
        })
    }
}
pub struct RuntimeInputs {
    pub base: PathBuf,
    pub params: ParamsSource,
    pub pc: bool,
    pub device_override: Option<String>,
}
impl RuntimeInputs {
    pub fn new(base: PathBuf) -> Self {
        Self {
            base,
            params: ParamsSource::Runtime,
            pc: !Path::new("/TICI").is_file(),
            device_override: None,
        }
    }
}
impl Inputs for RuntimeInputs {
    fn comma_connect_enabled(&self) -> bool {
        std::env::var("COMMA_CONNECT_ENABLED").as_deref() == Ok("1")
    }
    fn build_metadata(&mut self) -> Result<BuildMetadata, Error> {
        Ok(openpilot_runtime_version::get_build_metadata(&self.base)?)
    }
    fn params(&mut self) -> Result<Params, Error> {
        self.params.open()
    }
    fn is_pc(&self) -> bool {
        self.pc
    }
    fn version(&mut self) -> Result<String, Error> {
        Ok(openpilot_runtime_version::get_version(&self.base)?)
    }
    fn device_type(&mut self) -> Result<String, Error> {
        if let Some(device) = &self.device_override {
            return Ok(device.clone());
        }
        if self.pc {
            return Ok("pc".into());
        }
        let text = String::from_utf8(std::fs::read("/sys/firmware/devicetree/base/model")?)?;
        Ok(text
            .trim_matches('\0')
            .rsplit("comma ")
            .next()
            .unwrap_or("")
            .into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    struct EnvGuard {
        key: &'static str,
        previous: Option<OsString>,
    }

    impl EnvGuard {
        fn new(key: &'static str) -> Self {
            let previous = std::env::var_os(key);
            Self { key, previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    #[test]
    fn runtime_inputs_comma_connect_enabled_requires_exact_one() {
        let _guard = EnvGuard::new("COMMA_CONNECT_ENABLED");
        let inputs = RuntimeInputs::new(PathBuf::from("."));

        std::env::remove_var("COMMA_CONNECT_ENABLED");
        assert!(!inputs.comma_connect_enabled());

        for disabled in ["", "0", "false", "true", "1 ", " 1", "yes"] {
            std::env::set_var("COMMA_CONNECT_ENABLED", disabled);
            assert!(
                !inputs.comma_connect_enabled(),
                "expected disabled for {disabled:?}"
            );
        }

        std::env::set_var("COMMA_CONNECT_ENABLED", "1");
        assert!(inputs.comma_connect_enabled());
    }
}
