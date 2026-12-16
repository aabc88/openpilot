use std::{io, path::PathBuf};

#[derive(Clone, Debug)]
pub struct Config {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: String,
    pub gop: u32,
    pub ffmpeg: PathBuf,
    pub encoder: String,
    pub ffmpeg_threads: u32,
    pub requested_chunk_size: i64,
    pub wait_for_ack: bool,
    pub soft_ack: bool,
    pub dump: Option<PathBuf>,
}

impl Config {
    pub const MAX_FFMPEG_THREADS: u32 = 16;

    pub(super) fn validate_ffmpeg_threads(&self) -> io::Result<()> {
        if self.ffmpeg_threads > Self::MAX_FFMPEG_THREADS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "ffmpeg_threads must be between 0 (automatic) and 16",
            ));
        }
        Ok(())
    }
    pub(super) fn bytes(&self) -> io::Result<usize> {
        usize::try_from(self.width)
            .ok()
            .and_then(|width| width.checked_mul(usize::try_from(self.height).ok()?))
            .and_then(|pixels| pixels.checked_mul(4))
            .filter(|bytes| *bytes > 0)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "invalid H264 RGBA dimensions")
            })
    }

    pub(super) fn resolve(&self) -> io::Result<(String, String)> {
        let encoder = if self.encoder == "auto" {
            let names = super::probe::names(&self.ffmpeg, "-encoders", true).unwrap_or_default();
            ["h264_v4l2m2m", "h264_omx", "libx264"]
                .into_iter()
                .find(|name| names.contains(*name))
                .unwrap_or("libx264")
                .to_owned()
        } else {
            self.encoder.clone()
        };
        let names = super::probe::names(&self.ffmpeg, "-muxers", false)?;
        let muxer = ["h264", "rawvideo"]
            .into_iter()
            .find(|name| names.contains(*name))
            .ok_or_else(|| {
                io::Error::other("ffmpeg does not provide a usable raw H264 stdout muxer")
            })?;
        Ok((encoder, muxer.into()))
    }

    #[must_use]
    pub fn arguments(&self, encoder: &str, muxer: &str) -> Vec<String> {
        let fps = self.fps.max(1).to_string();
        let gop = self.gop.max(1).to_string();
        let dimensions = format!("{}x{}", self.width, self.height);
        let mut args = Vec::new();
        if encoder == "libx264" && self.ffmpeg_threads > 0 {
            // Bound both the RGBA conversion pool and the encoder pool. Limiting
            // only x264 leaves FFmpeg's automatically sized filter pool active.
            // Other encoders and the default automatic setting retain their policy.
            args.push("-filter_threads".to_owned());
            args.push(self.ffmpeg_threads.to_string());
        }
        args.extend(
            [
                "-hide_banner",
                "-loglevel",
                "warning",
                "-fflags",
                "nobuffer",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "-s:v",
                &dimensions,
                "-framerate",
                &fps,
                "-i",
                "pipe:0",
                "-an",
                "-c:v",
                encoder,
                "-b:v",
                &self.bitrate,
                "-maxrate",
                &self.bitrate,
                "-bufsize",
                &self.bitrate,
                "-g",
                &gop,
                "-bf",
                "0",
                "-flags",
                "+low_delay",
            ]
            .into_iter()
            .map(str::to_owned),
        );
        if encoder == "libx264" {
            if self.ffmpeg_threads > 0 {
                args.push("-threads:v".to_owned());
                args.push(self.ffmpeg_threads.to_string());
            }
            args.extend(
                [
                    "-preset",
                    "ultrafast",
                    "-tune",
                    "zerolatency",
                    "-profile:v",
                    "baseline",
                    "-pix_fmt",
                    "yuv420p",
                    "-x264-params",
                ]
                .into_iter()
                .map(str::to_owned),
            );
            args.push(format!(
                "keyint={gop}:min-keyint={gop}:scenecut=0:repeat-headers=1"
            ));
        } else {
            args.extend(
                [
                    "-pix_fmt",
                    if encoder == "h264_v4l2m2m" {
                        "nv12"
                    } else {
                        "yuv420p"
                    },
                ]
                .into_iter()
                .map(str::to_owned),
            );
        }
        args.extend(
            ["-flush_packets", "1", "-f", muxer, "pipe:1"]
                .into_iter()
                .map(str::to_owned),
        );
        args
    }
}

#[cfg(test)]
mod tests {
    use super::Config;
    use std::{io, path::PathBuf};

    fn sample_config(ffmpeg_threads: u32) -> Config {
        Config {
            width: 462,
            height: 1920,
            fps: 10,
            bitrate: "2400k".into(),
            gop: 1,
            ffmpeg: PathBuf::from("ffmpeg"),
            encoder: "libx264".into(),
            ffmpeg_threads,
            requested_chunk_size: 0,
            wait_for_ack: false,
            soft_ack: false,
            dump: None,
        }
    }

    #[test]
    fn ffmpeg_threads_applies_only_to_libx264_with_nonzero_budget() {
        for encoder in ["libx264", "h264_v4l2m2m", "h264_omx"] {
            let original = sample_config(0).arguments(encoder, "h264");
            let mut limited = sample_config(1).arguments(encoder, "h264");
            if encoder != "libx264" {
                assert_eq!(limited, original);
                continue;
            }
            assert!(!original.iter().any(|arg| arg == "-filter_threads"));
            assert!(!original.iter().any(|arg| arg == "-threads:v"));
            let filter_idx = limited
                .iter()
                .position(|arg| arg == "-filter_threads")
                .unwrap();
            let input_idx = limited.iter().position(|arg| arg == "-i").unwrap();
            let pipe_idx = limited.iter().position(|arg| arg == "pipe:0").unwrap();
            let threads_idx = limited
                .iter()
                .position(|arg| arg == "-threads:v")
                .unwrap();
            assert!(filter_idx < input_idx);
            assert!(threads_idx > pipe_idx);
            for flag in ["-filter_threads", "-threads:v"] {
                let index = limited.iter().position(|arg| arg == flag).unwrap();
                assert_eq!(limited[index + 1], "1");
                limited.drain(index..index + 2);
            }
            assert_eq!(limited, original);
        }
    }

    #[test]
    fn validate_ffmpeg_threads_checks_upper_bound() {
        for valid in [0, 1, 16] {
            assert!(sample_config(valid).validate_ffmpeg_threads().is_ok());
        }
        let err = sample_config(17).validate_ffmpeg_threads().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
