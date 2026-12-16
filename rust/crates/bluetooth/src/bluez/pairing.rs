use super::{client::Bluez, peer::Endpoint, state::Pair, Error, AGENT, DEVICE};
use crate::Address;
use dbus::arg::Variant;
use openpilot_logmessaged::JsonValue;

impl Bluez {
    pub async fn start_pair(&mut self, address: &Address) -> Result<(), Error> {
        self.start_pair_with(address, false).await
    }

    /// carrot `start_pair(mac, headless=True)` for Carrot-B1 enrollment.
    pub async fn start_pair_headless(&mut self, address: &Address) -> Result<(), Error> {
        self.start_pair_with(address, true).await
    }

    /// Waits for the running pair task; true when it ended paired.
    pub async fn pair_wait(&mut self) -> Result<bool, Error> {
        if let Some(done) = self.pair.join_next().await {
            done??;
        }
        Ok(matches!(self.shared.lock()?.pair, Pair::Paired { .. }))
    }

    async fn start_pair_with(&mut self, address: &Address, headless: bool) -> Result<(), Error> {
        if let Some(done) = self.pair.try_join_next() {
            done??;
        }
        if !self.pair.is_empty() {
            return Err(Error::Pairing);
        }
        let path = self.locate(address).await?;
        let peer = self.ensure().await?;
        let owner_peer = peer.clone();
        let register_peer = peer.clone();
        self.ensure_agent(
            headless,
            move || async move { owner_peer.owner().await },
            move |capability| async move {
                let agent = dbus::Path::new(AGENT).map_err(Error::Request)?;
                register_peer
                    .call::<_, ()>(
                        Endpoint {
                            path: "/org/bluez",
                            interface: "org.bluez.AgentManager1",
                            method: "RegisterAgent",
                            seconds: 10,
                        },
                        (agent, capability),
                    )
                    .await
            },
        )
        .await?;
        {
            let mut state = self.shared.lock()?;
            state.target = Some(path.to_string());
            state.auto_pair = headless;
            state.pair = Pair::Pairing {
                address: address.as_str().to_owned(),
            };
        }
        let shared = self.shared.clone();
        let address = address.as_str().to_owned();
        self.pair.spawn(async move {
            let result = async {
                peer.call::<_, ()>(
                    Endpoint {
                        path: &path,
                        interface: DEVICE,
                        method: "Pair",
                        seconds: 90,
                    },
                    (),
                )
                .await?;
                peer.call::<_, ()>(
                    Endpoint {
                        path: &path,
                        interface: "org.freedesktop.DBus.Properties",
                        method: "Set",
                        seconds: 10,
                    },
                    (DEVICE, "Trusted", Variant(true)),
                )
                .await?;
                shared.lock()?.pair = Pair::Paired {
                    address: address.clone(),
                    error: None,
                };
                if let Err(error) = peer
                    .call::<_, ()>(
                        Endpoint {
                            path: &path,
                            interface: DEVICE,
                            method: "Connect",
                            seconds: 20,
                        },
                        (),
                    )
                    .await
                {
                    shared.lock()?.pair = Pair::Paired {
                        address: address.clone(),
                        error: Some(error.to_string()),
                    };
                }
                Ok::<(), Error>(())
            }
            .await;
            if let Err(error) = result {
                shared.lock()?.pair = Pair::Error {
                    address,
                    error: error.to_string(),
                };
            }
            shared.finish()
        });
        Ok(())
    }

    /// obdd can restart BlueZ without restarting the web server. Agent
    /// registrations belong to the old bus owner, so re-query the current
    /// owner on every pairing attempt and re-register if it changed.
    async fn ensure_agent<FOwner, FutOwner, FRegister, FutRegister>(
        &mut self,
        headless: bool,
        get_owner: FOwner,
        register_agent: FRegister,
    ) -> Result<(), Error>
    where
        FOwner: FnOnce() -> FutOwner,
        FutOwner: std::future::Future<Output = Result<String, Error>>,
        FRegister: FnOnce(&'static str) -> FutRegister,
        FutRegister: std::future::Future<Output = Result<(), Error>>,
    {
        let current_owner = get_owner().await?;
        let needs_register = {
            let state = self.shared.lock()?;
            !self.registered || state.owner.as_deref() != Some(current_owner.as_str())
        };
        if needs_register {
            self.registered = false;
            {
                let mut state = self.shared.lock()?;
                state.owner = Some(current_owner);
            }
            let capability = if headless {
                "NoInputNoOutput"
            } else {
                "KeyboardDisplay"
            };
            register_agent(capability).await?;
            self.registered = true;
        }
        Ok(())
    }

    pub fn respond(&self, id: &str, value: JsonValue) -> Result<(), Error> {
        self.shared.respond(id, value)
    }

    pub async fn cancel_pair(&mut self) -> Result<(), Error> {
        let target = self.shared.lock()?.target.clone();
        if let (Some(path), Some(connection)) = (target, &self.connection) {
            if let Err(error) = connection
                .peer
                .call::<_, ()>(
                    Endpoint {
                        path: &path,
                        interface: DEVICE,
                        method: "CancelPairing",
                        seconds: 10,
                    },
                    (),
                )
                .await
            {
                eprintln!("Bluetooth CancelPairing: {error}");
            }
        }
        if let Some(done) = self.pair.try_join_next() {
            done??;
        }
        if !self.pair.is_empty() {
            self.pair.abort_all();
            while let Some(done) = self.pair.join_next().await {
                match done {
                    Err(error) if error.is_cancelled() => {
                        let mut state = self.shared.lock()?;
                        let address = match &state.pair {
                            Pair::Pairing { address }
                            | Pair::Paired { address, .. }
                            | Pair::Error { address, .. }
                            | Pair::Cancelled { address } => address.clone(),
                            Pair::Idle => return Err(Error::Property("pair address")),
                        };
                        state.pair = Pair::Cancelled { address };
                    }
                    Ok(result) => result?,
                    Err(error) => return Err(error.into()),
                }
            }
            self.shared.finish()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn pairing_agent_renews_only_after_bluez_owner_changes() {
        let mut client = Bluez::new(None);
        let registered_caps = Arc::new(Mutex::new(Vec::<&'static str>::new()));

        for (owner, expected_count) in [(":1.2", 1), (":1.2", 1), (":1.3", 2)] {
            let caps = Arc::clone(&registered_caps);
            client
                .ensure_agent(
                    false,
                    || async move { Ok(owner.to_owned()) },
                    |capability| async move {
                        caps.lock().unwrap().push(capability);
                        Ok(())
                    },
                )
                .await
                .unwrap();
            assert!(client.registered);
            assert_eq!(client.shared.lock().unwrap().owner.as_deref(), Some(owner));
            assert_eq!(registered_caps.lock().unwrap().len(), expected_count);
        }
        assert_eq!(
            *registered_caps.lock().unwrap(),
            vec!["KeyboardDisplay", "KeyboardDisplay"]
        );
    }

    #[tokio::test]
    async fn failed_reregister_after_owner_change_stays_unregistered_and_retries() {
        let mut client = Bluez::new(None);
        let calls = Arc::new(Mutex::new(Vec::<&'static str>::new()));

        let calls_first = Arc::clone(&calls);
        client
            .ensure_agent(
                false,
                || async { Ok(":1.2".to_owned()) },
                |cap| async move {
                    calls_first.lock().unwrap().push(cap);
                    Ok(())
                },
            )
            .await
            .unwrap();
        assert!(client.registered);

        let calls_fail = Arc::clone(&calls);
        let err = client
            .ensure_agent(
                true,
                || async { Ok(":1.3".to_owned()) },
                |cap| async move {
                    calls_fail.lock().unwrap().push(cap);
                    Err(Error::Timeout)
                },
            )
            .await;
        assert!(matches!(err, Err(Error::Timeout)));
        assert!(!client.registered);
        assert_eq!(client.shared.lock().unwrap().owner.as_deref(), Some(":1.3"));

        // Even though state.owner is already ":1.3", !self.registered must force retry.
        let calls_retry = Arc::clone(&calls);
        client
            .ensure_agent(
                true,
                || async { Ok(":1.3".to_owned()) },
                |cap| async move {
                    calls_retry.lock().unwrap().push(cap);
                    Ok(())
                },
            )
            .await
            .unwrap();
        assert!(client.registered);
        assert_eq!(
            *calls.lock().unwrap(),
            vec!["KeyboardDisplay", "NoInputNoOutput", "NoInputNoOutput"]
        );
    }

    #[tokio::test]
    async fn owner_query_error_preserves_existing_registration_state() {
        let mut client = Bluez::new(None);
        client
            .ensure_agent(
                false,
                || async { Ok(":1.2".to_owned()) },
                |_| async { Ok(()) },
            )
            .await
            .unwrap();

        let registered = Arc::new(Mutex::new(false));
        let registered_flag = Arc::clone(&registered);
        let err = client
            .ensure_agent(
                false,
                || async { Err(Error::Closed) },
                |_| async move {
                    *registered_flag.lock().unwrap() = true;
                    Ok(())
                },
            )
            .await;
        assert!(matches!(err, Err(Error::Closed)));
        assert!(!*registered.lock().unwrap());
        assert!(client.registered);
        assert_eq!(client.shared.lock().unwrap().owner.as_deref(), Some(":1.2"));
    }
}
