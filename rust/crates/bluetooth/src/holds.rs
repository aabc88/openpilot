use crate::types::{HoldSource, Seconds, Token};
use indexmap::IndexMap;

pub(crate) struct Hold {
    pub token: Token,
    pub started: Seconds,
    pub last: Option<Seconds>,
    pub expired: bool,
    /// Long gesture blocked (daemon: not in D, brake, gas, button, or disengage).
    /// Unlike `expired`, a cancelled hold still allows short swipes/taps/keys.
    pub cancelled: bool,
    /// Fired on press as an immediate short token.
    pub short_fired: bool,
}

pub(crate) fn update(
    holds: &mut IndexMap<HoldSource, Hold>,
    source: HoldSource,
    token: Option<Token>,
    started: Seconds,
) {
    let mut cancelled = false;
    if let Some(previous) = holds.get_mut(&source) {
        if Some(&previous.token) != token.as_ref() {
            if previous.last.is_some() || previous.expired || previous.short_fired {
                previous.expired = true;
                return;
            }
            cancelled = previous.cancelled;
            holds.shift_remove(&source);
        }
    }
    if !holds.contains_key(&source) {
        if let Some(token) = token {
            holds.insert(
                source,
                Hold {
                    token,
                    started,
                    last: None,
                    expired: false,
                    cancelled,
                    short_fired: false,
                },
            );
        }
    }
}
