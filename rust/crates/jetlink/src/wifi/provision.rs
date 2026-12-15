//! The ssikssik parked HELLO extension. Never use Carrot's multi-profile publisher.
use super::Stage;
use base64::{engine::general_purpose::STANDARD, Engine};
use dbus::{
    arg::PropMap,
    blocking::{stdintf::org_freedesktop_dbus::Properties, Connection},
    Path,
};
use ring::{aead, agreement, hkdf, rand::SystemRandom};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, time::Duration};

pub(crate) struct Offer {
    public: [u8; 32],
    challenge: [u8; 16],
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|x| format!("{x:02x}")).collect()
}

impl Offer {
    pub(super) fn parse(value: Value) -> Result<Self, Stage> {
        let key = value["key"]
            .as_str()
            .filter(|v| v.len() == 44)
            .ok_or(Stage::Failed)?;
        let public: [u8; 32] = STANDARD
            .decode(key)
            .map_err(|_| Stage::Failed)?
            .try_into()
            .map_err(|_| Stage::Failed)?;
        let text = value["challenge"]
            .as_str()
            .filter(|s| s.len() == 32 && s.bytes().all(|x| x.is_ascii_hexdigit()))
            .ok_or(Stage::Failed)?;
        let mut challenge = [0; 16];
        for (i, v) in challenge.iter_mut().enumerate() {
            *v = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).map_err(|_| Stage::Failed)?;
        }
        if public == [0; 32] {
            return Err(Stage::Failed);
        }
        Ok(Self { public, challenge })
    }

    pub(super) fn fingerprint(&self) -> String {
        hex(&Sha256::digest(self.public))
    }

    // Match tools/jetlink/ssikssik_wifi.py. Check the public key before
    // requesting the active profile. Only the sealed bytes leave this thread.
    fn seal(self, profile: impl FnOnce() -> Result<Profile, Stage>) -> Result<String, Stage> {
        let private =
            agreement::EphemeralPrivateKey::generate(&agreement::X25519, &SystemRandom::new())
                .map_err(|_| Stage::Failed)?;
        let header = private.compute_public_key().map_err(|_| Stage::Failed)?;
        let peer = agreement::UnparsedPublicKey::new(&agreement::X25519, self.public);
        let salt = hkdf::Salt::new(hkdf::HKDF_SHA256, &self.challenge);
        let prk = agreement::agree_ephemeral(private, &peer, |shared| salt.extract(shared))
            .map_err(|_| Stage::Failed)?;
        let okm = prk
            .expand(&[b"ssikssik-wifi-v1"], &aead::CHACHA20_POLY1305)
            .map_err(|_| Stage::Failed)?;
        let key = aead::LessSafeKey::new(aead::UnboundKey::from(okm));
        let nonce = aead::Nonce::try_assume_unique_for_key(&self.challenge[..12])
            .map_err(|_| Stage::Failed)?;
        let aad = [header.as_ref(), &self.public].concat();
        let mut bytes = serde_json::to_vec(&profile()?).map_err(|_| Stage::Failed)?;
        key.seal_in_place_append_tag(nonce, aead::Aad::from(aad), &mut bytes)
            .map_err(|_| Stage::Failed)?;
        let packet = STANDARD.encode([header.as_ref(), &bytes].concat());
        if packet.len() > 1024 {
            return Err(Stage::Unsupported);
        }
        Ok(packet)
    }
}

#[derive(Serialize)]
struct Profile {
    ssid: String,
    security: String,
    psk: String,
    hidden: bool,
}

type Settings = HashMap<String, PropMap>;
const NM: &str = "org.freedesktop.NetworkManager";
const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
const CONNECTION: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const WIFI: &str = "802-11-wireless";
const SECURITY: &str = "802-11-wireless-security";

fn text<'a>(settings: &'a Settings, group: &str, field: &str) -> Option<&'a str> {
    settings.get(group)?.get(field)?.0.as_str()
}

fn read_profile(
    settings: &Settings,
    secret: impl FnOnce() -> Result<String, Stage>,
) -> Result<Profile, Stage> {
    if text(settings, WIFI, "mode").is_some_and(|v| v != "infrastructure") {
        return Err(Stage::Unsupported);
    }
    let security = text(settings, SECURITY, "key-mgmt")
        .filter(|v| matches!(*v, "wpa-psk" | "sae"))
        .ok_or(Stage::Unsupported)?;
    let wifi = settings.get(WIFI).ok_or(Stage::Missing)?;
    let ssid = wifi
        .get("ssid")
        .and_then(|v| v.0.as_iter())
        .ok_or(Stage::Unsupported)?
        .map(|v| u8::try_from(v.as_u64()?).ok())
        .collect::<Option<Vec<_>>>()
        .filter(|v| (1..=32).contains(&v.len()))
        .ok_or(Stage::Unsupported)?;
    let hidden = wifi.get("hidden").is_some_and(|v| v.0.as_i64() == Some(1));
    let psk = secret()?;
    let min = if security == "wpa-psk" { 8 } else { 1 };
    let raw =
        security == "wpa-psk" && psk.len() == 64 && psk.bytes().all(|x| x.is_ascii_hexdigit());
    if psk.contains('\0') || (!raw && !(min..=63).contains(&psk.len())) {
        return Err(Stage::Missing);
    }
    Ok(Profile {
        ssid: hex(&ssid),
        security: security.to_owned(),
        psk,
        hidden,
    })
}

fn active_profile(current: &dyn Fn() -> bool) -> Result<Profile, Stage> {
    if !current() {
        return Err(Stage::Failed);
    }
    let bus = Connection::new_system().map_err(|_| Stage::Missing)?;
    let limit = Duration::from_secs(1);
    let manager = bus.with_proxy(NM, "/org/freedesktop/NetworkManager", limit);
    let paths: Vec<Path<'static>> = manager
        .get(NM, "ActiveConnections")
        .map_err(|_| Stage::Missing)?;
    for path in paths {
        if !current() {
            return Err(Stage::Failed);
        }
        let active = bus.with_proxy(NM, path, limit);
        let prop = |name| active.get::<u32>(ACTIVE, name).ok();
        if active.get::<String>(ACTIVE, "Type").ok().as_deref() != Some(WIFI)
            || prop("State") != Some(2)
        {
            continue;
        }
        let connection: Path<'static> = active
            .get(ACTIVE, "Connection")
            .map_err(|_| Stage::Missing)?;
        let saved = bus.with_proxy(NM, connection.clone(), limit);
        let (settings,): (Settings,) = saved
            .method_call(CONNECTION, "GetSettings", ())
            .map_err(|_| Stage::Missing)?;
        let live = || {
            current()
                && prop("State") == Some(2)
                && active
                    .get::<Path<'static>>(ACTIVE, "Connection")
                    .ok()
                    .as_ref()
                    == Some(&connection)
        };
        let profile = read_profile(&settings, || {
            if !live() || !current() {
                return Err(Stage::Missing);
            }
            let (secrets,): (Settings,) = saved
                .method_call(CONNECTION, "GetSecrets", (SECURITY,))
                .map_err(|_| Stage::Missing)?;
            text(&secrets, SECURITY, "psk")
                .map(str::to_owned)
                .ok_or(Stage::Missing)
        })?;
        if !live() {
            return Err(Stage::Missing);
        }
        return Ok(profile);
    }
    Err(Stage::Missing)
}

pub(crate) fn prepare(offer: Offer, current: &dyn Fn() -> bool) -> Result<String, Stage> {
    offer.seal(|| active_profile(current))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbus::arg::Variant;
    use serde_json::json;

    fn settings(kind: &str, mode: &str) -> Settings {
        let mut wifi = PropMap::new();
        wifi.insert("ssid".into(), Variant(Box::new(b"test-only".to_vec())));
        wifi.insert("mode".into(), Variant(Box::new(mode.to_owned())));
        wifi.insert("hidden".into(), Variant(Box::new(true)));
        let mut auth = PropMap::new();
        auth.insert("key-mgmt".into(), Variant(Box::new(kind.to_owned())));
        Settings::from([(WIFI.into(), wifi), (SECURITY.into(), auth)])
    }

    #[test]
    fn only_a_supported_active_station_profile_reaches_sealing() {
        for (kind, mode) in [
            ("open", "infrastructure"),
            ("wpa-eap", "infrastructure"),
            ("sae", "ap"),
        ] {
            assert!(matches!(
                read_profile(&settings(kind, mode), || panic!("no lookup")),
                Err(Stage::Unsupported)
            ));
        }
        for (kind, value) in [("sae", "테스트"), ("wpa-psk", "fixture-network")] {
            let profile =
                read_profile(&settings(kind, "infrastructure"), || Ok(value.into())).unwrap();
            assert_eq!(profile.ssid, "746573742d6f6e6c79");
            assert_eq!(profile.psk, value);
            assert!(profile.hidden);
        }
        assert!(read_profile(
            &settings("wpa-psk", "infrastructure"),
            || Ok("short".into())
        )
        .is_err());
    }

    #[test]
    fn malformed_or_low_order_public_keys_do_not_trigger_a_profile_read() {
        for key in [
            STANDARD.encode([0; 32]),
            STANDARD.encode([1; 31]),
            "!".repeat(44),
        ] {
            assert!(Offer::parse(json!({"key":key,"challenge":"ac".repeat(16)})).is_err());
        }
        for challenge in ["ff".repeat(15), "한".repeat(16), "zz".repeat(16)] {
            assert!(
                Offer::parse(json!({"key":STANDARD.encode([7;32]),"challenge":challenge})).is_err()
            );
        }
        let mut public = [0; 32];
        public[0] = 1;
        assert_eq!(
            Offer {
                public,
                challenge: [5; 16]
            }
            .seal(|| panic!("low order")),
            Err(Stage::Failed)
        );
    }

    #[test]
    fn sealed_packet_is_bound_to_receiver_challenge_and_sender() {
        let receiver =
            agreement::EphemeralPrivateKey::generate(&agreement::X25519, &SystemRandom::new())
                .unwrap();
        let public = receiver.compute_public_key().unwrap();
        let offer = Offer::parse(
            json!({"key":STANDARD.encode(public.as_ref()),"challenge":"ad".repeat(16)}),
        )
        .unwrap();
        let encoded = offer
            .seal(|| {
                read_profile(&settings("sae", "infrastructure"), || {
                    Ok("fixture-only".into())
                })
            })
            .unwrap();
        let data = STANDARD.decode(encoded).unwrap();
        let (header, sealed) = data.split_at(32);
        assert!(!data.windows(12).any(|v| v == b"fixture-only"));
        let peer = agreement::UnparsedPublicKey::new(&agreement::X25519, header);
        let challenge = [0xad; 16];
        let key = agreement::agree_ephemeral(receiver, &peer, |secret| {
            let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &challenge).extract(secret);
            let okm = prk
                .expand(&[b"ssikssik-wifi-v1"], &aead::CHACHA20_POLY1305)
                .unwrap();
            aead::LessSafeKey::new(aead::UnboundKey::from(okm))
        })
        .unwrap();
        let aad = [header, public.as_ref()].concat();
        let open = |mut bytes: Vec<u8>, nonce: [u8; 12]| {
            key.open_in_place(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(&aad),
                &mut bytes,
            )
            .ok()
            .map(|plain| serde_json::from_slice::<Value>(plain).unwrap())
        };
        assert!(open(sealed.to_vec(), [0; 12]).is_none());
        let mut changed = sealed.to_vec();
        changed[0] ^= 1;
        assert!(open(changed, [0xad; 12]).is_none());
        assert_eq!(
            open(sealed.to_vec(), [0xad; 12]).unwrap(),
            json!({"security":"sae","hidden":true,"psk":"fixture-only","ssid":"746573742d6f6e6c79"})
        );
    }
}
