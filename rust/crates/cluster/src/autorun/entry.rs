use super::{Encoder, Output, RunRequest};
use crate::Error;

#[derive(Debug, thiserror::Error)]
pub enum Failure {
    #[error("H264 pipeline initialization failed: {0}")]
    H264Initialization(#[source] Error),
    #[error(transparent)]
    Runtime(#[from] Error),
}

pub trait Entrypoint {
    /// # Errors
    /// Distinguishes an H264 initialization failure from other entrypoint failures.
    fn run(&mut self, request: RunRequest) -> Result<(), Failure>;
}

#[must_use]
pub const fn encoder_name(encoder: Encoder) -> &'static str {
    match encoder {
        Encoder::Auto => "auto",
        Encoder::Jpeg => "jpeg",
        Encoder::Hardware => "hardware",
        Encoder::Software => "software",
    }
}

/// # Errors
/// Only automatic USB H264 initialization advances the source encoder sequence.
pub fn run_once(
    entrypoint: &mut impl Entrypoint,
    hud_mode: i64,
    configured_encoder: Encoder,
    output: Output,
    gpu_active: bool,
    board: bool,
) -> Result<(), Failure> {
    let sequence = if output.usb() {
        configured_encoder.sequence(board)
    } else {
        std::slice::from_ref(&configured_encoder)
    };
    for (index, &active_encoder) in sequence.iter().enumerate() {
        if output.usb() {
            println!(
                "[cluster_autorun] starting HUD encoder {} (setting={}:{})",
                encoder_name(active_encoder),
                configured_encoder.setting(),
                encoder_name(configured_encoder),
            );
        } else {
            println!("[cluster_autorun] starting HUD window fallback");
        }
        let result = entrypoint.run(RunRequest {
            hud_mode,
            configured_encoder,
            active_encoder,
            output,
            usbgpu_active: gpu_active,
        });
        match result {
            Ok(()) => return Ok(()),
            Err(Failure::H264Initialization(error))
                if output.usb()
                    && matches!(configured_encoder, Encoder::Auto)
                    && index + 1 < sequence.len() =>
            {
                println!(
                    "[cluster_autorun] HUD encoder {} failed; falling back to {}",
                    encoder_name(active_encoder),
                    encoder_name(sequence[index + 1]),
                );
                eprintln!("{error}");
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[must_use]
pub fn disconnected(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(error);
    let mut seen = Vec::new();
    while let Some(error) = current {
        if seen.iter().any(|&previous| std::ptr::eq(previous, error)) {
            break;
        }
        seen.push(error);
        let message = error.to_string().to_lowercase();
        if [
            "usb display disconnected",
            "no such device",
            "device has been disconnected",
        ]
        .iter()
        .any(|marker| message.contains(marker))
        {
            return true;
        }
        current = error.source();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{disconnected, run_once, Entrypoint, Failure};
    use crate::{
        autorun::{Encoder, Output, RunRequest},
        Error,
    };
    use std::io;

    #[test]
    fn usb_disconnect_errors_are_recognized_without_hiding_unrelated_failures() {
        let unplug = Failure::Runtime(Error::Disconnected(Box::new(Error::Io(
            io::Error::other("device has been disconnected"),
        ))));
        assert!(disconnected(&unplug));

        let no_dev = Failure::Runtime(Error::Io(io::Error::other("No such device")));
        assert!(disconnected(&no_dev));

        let unrelated = Failure::Runtime(Error::Io(io::Error::other("bad encoder input")));
        assert!(!disconnected(&unrelated));
    }

    #[test]
    fn auto_encoder_falls_back_through_usb_sequence_on_h264_init_failure() {
        struct FailH264 {
            attempts: Vec<Encoder>,
        }
        impl Entrypoint for FailH264 {
            fn run(&mut self, request: RunRequest) -> Result<(), Failure> {
                self.attempts.push(request.active_encoder);
                if matches!(request.active_encoder, Encoder::Jpeg) {
                    Ok(())
                } else {
                    Err(Failure::H264Initialization(Error::Io(io::Error::other(
                        "init failed",
                    ))))
                }
            }
        }

        let mut board_entry = FailH264 {
            attempts: Vec::new(),
        };
        run_once(&mut board_entry, 1, Encoder::Auto, Output::Usb, false, true).unwrap();
        assert_eq!(board_entry.attempts.len(), 3);
        assert!(matches!(board_entry.attempts[0], Encoder::Hardware));
        assert!(matches!(board_entry.attempts[1], Encoder::Software));
        assert!(matches!(board_entry.attempts[2], Encoder::Jpeg));

        let mut pc_entry = FailH264 {
            attempts: Vec::new(),
        };
        run_once(&mut pc_entry, 1, Encoder::Auto, Output::Usb, false, false).unwrap();
        assert_eq!(pc_entry.attempts.len(), 2);
        assert!(matches!(pc_entry.attempts[0], Encoder::Software));
        assert!(matches!(pc_entry.attempts[1], Encoder::Jpeg));
    }
}
