use super::{Client, Transport};
use crate::{model_spec::ModelSpec, Deadline, Error};
use serde_json::{json, Value};
use std::{fs::File, io::Read, path::Path, time::Duration};
impl<T: Transport> Client<T> {
    pub(super) fn prepare_legacy_model(&mut self, spec: &ModelSpec) -> Result<Value, Error> {
        self.require_setup()?;
        let app = self
            .app
            .as_ref()
            .ok_or(Error::Contract("App setup missing"))?;
        let (cache, connected) = (app.cache.clone(), app.connected.clone());
        let status = self.status.clone();
        let mut last_progress = 0u64;
        let path = super::model_cache::model_file(
            &cache,
            spec,
            move || {
                if !(connected)() {
                    return Err(Error::Closed);
                }
                Ok(())
            },
            move |stage, fraction| {
                let now = crate::now_ns();
                if now.saturating_sub(last_progress) < 1_000_000_000 {
                    return;
                }
                last_progress = now;
                if let Ok(mut value) = status.lock() {
                    value["state"] = json!("loading");
                    value["preparation"] = json!({"stage":stage,"fraction":fraction,"message":"Preparing verified Cinque v2 for Jetlink"});
                }
            },
        )?;
        self.require_setup()?;
        let deadline = Deadline::after(Duration::from_secs(60))?;
        let sequence = self.send(
            3,
            &serde_json::to_vec(
                &json!({"sha256":spec.sha256,"nbytes":spec.nbytes,"frame_skip":4}),
            )?,
            deadline,
        )?;
        let state: Value =
            serde_json::from_slice(&self.expect_setup(4, sequence, deadline)?.payload)?;
        if state["state"] != "need_upload" {
            return Ok(state);
        }
        self.upload_model(&path, spec, &state)
    }
    /// The App answered need_upload for the model picked on the comma:
    /// download its ONNX (verified against the catalog's sha256 and size) and
    /// upload it. The local copy goes once the App has it, since the App keeps
    /// its own and an 800 MB file per past pick would fill /data.
    pub(super) fn upload_picked_model(
        &mut self,
        pick: &crate::app_pick::AppPick,
        orin: bool,
    ) -> Result<Value, Error> {
        if orin {
            self.require_parked_setup()?;
        } else {
            self.require_setup()?;
        }
        let app = self
            .app
            .as_ref()
            .ok_or(Error::Contract("App setup missing"))?;
        let (cache, connected) = (app.cache.clone(), app.connected.clone());
        let parked = app.parked.clone();
        let in_park = app.in_park.clone();
        let status = self.status.clone();
        let mut last_progress = 0u64;
        let message = format!("Downloading {} for Jetlink", pick.name);
        let path = super::model_cache::model_file_from(
            &cache,
            &pick.spec,
            &pick.url,
            move || {
                if !(connected)() || (orin && !parked() && !in_park()) {
                    return Err(Error::Closed);
                }
                Ok(())
            },
            move |stage, fraction| {
                let now = crate::now_ns();
                if now.saturating_sub(last_progress) < 1_000_000_000 {
                    return;
                }
                last_progress = now;
                if let Ok(mut value) = status.lock() {
                    value["state"] = json!("loading");
                    value["preparation"] =
                        json!({"stage":stage,"fraction":fraction,"message":message});
                }
            },
        )?;
        // The download can take minutes: ask again, the App may have the
        // model meanwhile (its owner imported it) or be building it.
        if orin {
            self.require_parked_setup()?;
        } else {
            self.require_setup()?;
        }
        let deadline = Deadline::after(Duration::from_secs(60))?;
        let sequence = self.send(
            3,
            &serde_json::to_vec(&json!({"sha256":pick.spec.sha256,"nbytes":pick.spec.nbytes,"frame_skip":pick.spec.frame_skip}))?,
            deadline,
        )?;
        let state: Value =
            serde_json::from_slice(&self.expect_setup(4, sequence, deadline)?.payload)?;
        if state["state"] != "need_upload" {
            return Ok(state);
        }
        let state = self.upload_stream(File::open(&path)?, pick.spec.nbytes, &state, orin)?;
        if state["state"] != "failed" {
            let _ = std::fs::remove_file(&path);
        }
        Ok(state)
    }
    /// Download any built-in or dynamic `standard-v1` Orin model (`ETCW`, `BEHAVIOR`,
    /// HuggingFace exports, or comma LFS) on the comma and upload it to the Jetson.
    pub(super) fn upload_orin_entry(
        &mut self,
        cache: &Path,
        entry: &openpilot_ssikssik::catalog::ModelEntry,
    ) -> Result<Value, Error> {
        self.require_parked_setup()?;
        let app = self
            .app
            .as_ref()
            .ok_or(Error::Contract("App setup missing"))?;
        let connected = app.connected.clone();
        let parked = app.parked.clone();
        let in_park = app.in_park.clone();
        let status = self.status.clone();
        let mut last_progress = 0u64;
        let message = format!("Downloading {} for Jetlink", entry.name);
        let path = super::model_cache::download_orin_model(
            cache,
            entry,
            move || {
                if !(connected)() || (!parked() && !in_park()) {
                    return Err(Error::Closed);
                }
                Ok(())
            },
            move |stage, fraction| {
                let now = crate::now_ns();
                if now.saturating_sub(last_progress) < 1_000_000_000 {
                    return;
                }
                last_progress = now;
                if let Ok(mut value) = status.lock() {
                    value["state"] = json!("loading");
                    value["preparation"] =
                        json!({"stage":stage,"fraction":fraction,"message":message});
                }
            },
        )?;
        self.require_parked_setup()?;
        let deadline = Deadline::after(Duration::from_secs(60))?;
        let sequence = self.send(
            3,
            &serde_json::to_vec(&json!({"sha256":entry.sha,"nbytes":entry.size,"frame_skip":4}))?,
            deadline,
        )?;
        let state: Value =
            serde_json::from_slice(&self.expect_setup(4, sequence, deadline)?.payload)?;
        if state["state"] != "need_upload" {
            return Ok(state);
        }
        self.upload_stream(File::open(&path)?, entry.size, &state, true)
    }
    pub(super) fn require_parked_setup(&self) -> Result<(), Error> {
        self.require_setup()?;
        if self.app.as_ref().is_some_and(|app| (app.parked)() || (app.in_park)()) {
            Ok(())
        } else {
            Err(Error::Contract("Orin model preparation requires parking"))
        }
    }
    // Python stores each model under the first 16 hex digits. Verify the
    // complete identity on the same open descriptor before sending any data.
    pub(super) fn upload_cached_orin(
        &mut self,
        root: &Path,
        sha: &str,
        size: u64,
        state: &Value,
    ) -> Result<Option<Value>, Error> {
        use sha2::{Digest, Sha256};
        use std::io::Seek;
        use std::os::unix::fs::OpenOptionsExt;
        self.require_parked_setup()?;
        if !super::valid_sha(sha) {
            return Err(Error::Contract("invalid Orin hash"));
        }
        let path = root.join(format!("{}.onnx", &sha[..16]));
        let mut input = match File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let meta = input.metadata()?;
        if !meta.is_file() || meta.len() != size {
            return Err(Error::Contract("Orin cache size"));
        }
        let mut digest = Sha256::new();
        let mut block = vec![0; 4 << 20];
        loop {
            self.require_parked_setup()?;
            let count = input.read(&mut block)?;
            if count == 0 {
                break;
            }
            digest.update(&block[..count]);
        }
        if format!("{:x}", digest.finalize()) != sha {
            return Err(Error::Contract("Orin cache hash"));
        }
        drop(block);
        input.rewind()?;
        self.upload_stream(input, size, state, true).map(Some)
    }

    fn upload_model(
        &mut self,
        path: &Path,
        spec: &ModelSpec,
        state: &Value,
    ) -> Result<Value, Error> {
        self.upload_stream(File::open(path)?, spec.nbytes, state, false)
    }
    fn upload_stream(
        &mut self,
        mut input: File,
        size_bytes: u64,
        state: &Value,
        parked: bool,
    ) -> Result<Value, Error> {
        let check = |client: &Self| {
            if parked {
                client.require_parked_setup()
            } else {
                client.require_setup()
            }
        };
        let chunk = match state.get("chunk") {
            None | Some(Value::Null) => 4 << 20,
            Some(value) => match value.as_u64() {
                Some(0) => 4 << 20,
                Some(size) if size <= ((16 << 20) - 8) => size as usize,
                _ => return Err(Error::Contract("invalid model upload chunk")),
            },
        };
        check(self)?;
        if input.metadata()?.len() != size_bytes {
            return Err(Error::Contract("model upload file size changed"));
        }
        let mut buffer = vec![0; chunk + 8];
        let mut sent = 0u64;
        loop {
            check(self)?;
            let count = input.read(&mut buffer[8..])?;
            if count == 0 {
                break;
            }
            if sent.saturating_add(count as u64) > size_bytes {
                return Err(Error::Contract("model upload file grew"));
            }
            buffer[..8].copy_from_slice(&sent.to_le_bytes());
            self.send(
                5,
                &buffer[..count + 8],
                Deadline::after(Duration::from_secs(10))?,
            )?;
            sent += count as u64;
            if let Ok(mut value) = self.status.lock() {
                value["preparation"] = json!({"stage":"upload","fraction":sent as f64/size_bytes as f64,"message":"Uploading verified Jetlink model"});
            }
        }
        if sent != size_bytes {
            return Err(Error::Contract("model upload file truncated"));
        }
        check(self)?;
        let deadline = Deadline::after(Duration::from_secs(300))?;
        let sequence = self.send(6, b"{}", deadline)?;
        serde_json::from_slice(&self.expect_setup(4, sequence, deadline)?.payload)
            .map_err(Error::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        client::Message,
        wire::{Header, Version},
    };
    use std::collections::VecDeque;
    struct Wire {
        chunks: Vec<(u64, Vec<u8>)>,
        pending: VecDeque<Message>,
        spec: Value,
        done: bool,
    }
    impl Transport for Wire {
        fn send(&mut self, bytes: &[u8], _: Deadline) -> Result<(), Error> {
            let h = Header::decode_version(bytes[..32].try_into().unwrap(), Version::V2)?;
            let p = &bytes[32..32 + h.length as usize];
            match h.kind {
                5 => self.chunks.push((
                    u64::from_le_bytes(p[..8].try_into().unwrap()),
                    p[8..].to_vec(),
                )),
                6 => {
                    self.done = true;
                    let payload = serde_json::to_vec(&json!({"state":"ready","spec":self.spec}))?;
                    self.pending.push_back(Message {
                        header: Header {
                            kind: 4,
                            sequence: h.sequence,
                            flags: 0,
                            length: payload.len() as u32,
                            reserved: 0,
                        },
                        payload,
                    });
                }
                _ => panic!("unexpected upload message"),
            }
            Ok(())
        }
        fn receive(&mut self, _: Deadline) -> Result<Message, Error> {
            self.pending.pop_front().ok_or(Error::Closed)
        }
        fn close(&mut self) {}
    }
    #[test]
    fn actual_wire_upload_uses_offsets_done_response_and_disconnect_cancellation() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("fixture.onnx");
        let data = b"abcdefghijklmnopqrst";
        std::fs::write(&path, data).unwrap();
        let mut spec = ModelSpec::parse(crate::model_spec::LEGACY_JSON.as_bytes()).unwrap();
        spec.nbytes = data.len() as u64;
        let wire = || Wire {
            chunks: Vec::new(),
            pending: VecDeque::new(),
            spec: serde_json::to_value(&spec).unwrap(),
            done: false,
        };
        let mut cached = Client::app(wire(), root.path().to_owned());
        let sha = format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(data));
        let path_cached = root.path().join(format!("{}.onnx", &sha[..16]));
        let state = json!({"chunk":5});
        cached.app.as_mut().unwrap().parked = std::sync::Arc::new(|| false);
        assert!(cached
            .upload_cached_orin(root.path(), &sha, spec.nbytes, &state)
            .is_err());
        cached.app.as_mut().unwrap().parked = std::sync::Arc::new(|| true);
        assert!(cached
            .upload_cached_orin(root.path(), &sha, spec.nbytes, &state)
            .unwrap()
            .is_none());
        std::fs::write(&path_cached, [0; 20]).unwrap();
        assert!(cached
            .upload_cached_orin(root.path(), &sha, spec.nbytes, &state)
            .is_err());
        assert!(cached.transport.chunks.is_empty());
        std::fs::write(&path_cached, data).unwrap();
        assert!(cached
            .upload_cached_orin(root.path(), &sha, spec.nbytes, &state)
            .unwrap()
            .is_some());
        assert_eq!(cached.transport.chunks.len(), 4);
        let mut interrupted = Client::app(wire(), root.path().to_owned());
        let observations = std::sync::atomic::AtomicUsize::new(0);
        interrupted.app.as_mut().unwrap().parked = std::sync::Arc::new(move || {
            observations.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 5
        });
        assert!(interrupted
            .upload_cached_orin(root.path(), &sha, spec.nbytes, &state)
            .is_err());
        assert_eq!(interrupted.transport.chunks.len(), 1);
        assert!(!interrupted.transport.done);
        assert!(path_cached.exists());
        let mut client = Client::app(wire(), root.path().to_owned());
        assert_eq!(
            client
                .upload_model(&path, &spec, &json!({"chunk":5}))
                .unwrap()["state"],
            "ready"
        );
        assert_eq!(
            client
                .transport
                .chunks
                .iter()
                .map(|(offset, _)| *offset)
                .collect::<Vec<_>>(),
            [0, 5, 10, 15]
        );
        assert_eq!(
            client
                .transport
                .chunks
                .iter()
                .flat_map(|(_, bytes)| bytes.iter().copied())
                .collect::<Vec<_>>(),
            data
        );
        assert!(client.transport.done);
        let checks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let read = checks.clone();
        let mut client = Client::app(wire(), root.path().to_owned());
        client.set_connected_check(std::sync::Arc::new(move || {
            read.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2
        }));
        assert!(client
            .upload_model(&path, &spec, &json!({"chunk":5}))
            .is_err());
        assert_eq!(client.transport.chunks.len(), 1);
        assert!(!client.transport.done);
        for invalid in [json!(-1), json!("5"), json!(32 << 20)] {
            let mut client = Client::app(wire(), root.path().to_owned());
            assert!(client
                .upload_model(&path, &spec, &json!({"chunk":invalid}))
                .is_err());
            assert!(client.transport.chunks.is_empty());
        }
    }
}
