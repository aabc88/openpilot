//! Read only the C4 image capabilities and the current bt2 migration marker.
//! This web view never initiates an OS change.
use openpilot_ssikssik::peripherals::{c4_variant, BT2_MARKER};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

pub(super) struct Support {
    pub image_required: bool,
    migration_root: Option<PathBuf>,
}

impl Support {
    pub fn at(root: &Path) -> Self {
        let variant = c4_variant(root);
        let image_required = variant.as_ref().is_some_and(|v| !v.is_empty())
            && (!root.join("usr/comma/bluetooth-radio").is_file()
                || !root.join("usr/libexec/bluetooth/bluetoothd").is_file());
        let migration_root = matches!(variant.as_deref(), Some("20.8" | "20.8-ssikssik-bt1"))
            .then(|| root.to_owned());
        Self {
            image_required,
            migration_root,
        }
    }

    pub fn bt2_status(&self) -> Option<&'static str> {
        let root = self.migration_root.as_ref()?;
        Some(
            match fs::read_to_string(root.join(BT2_MARKER.trim_start_matches('/'))) {
                Err(e) if e.kind() == ErrorKind::NotFound => "waiting",
                Ok(marker)
                    if fs::read_to_string(root.join("proc/sys/kernel/random/boot_id"))
                        .is_ok_and(|id| {
                            !id.trim().is_empty() && marker.trim() == format!("ready {}", id.trim())
                        }) =>
                {
                    "ready"
                }
                _ => "paused",
            },
        )
    }
}
