//! Suspension requires explicit, current route metadata; absent categories do not count.
use super::transport::Service;
#[derive(Debug, Default)]
pub struct RoadPolicy<'a> {
    pub service: Service,
    pub schema_version: u16,
    pub connected: bool,
    pub session_id: &'a str,
    pub navigation_present: bool,
    pub off_route: bool,
    pub lane_present: bool,
    pub road_category_valid: bool,
    pub road_category: u8,
    pub received_mono_ns: u64,
}
impl RoadPolicy<'_> {
    /// Returns `Some(true)` on a fresh explicit motorway class, `Some(false)`
    /// on a fresh explicit non-motorway class, and `None` when `carrotNavi`
    /// cannot classify the road (so callers may fall back to stock HDA).
    pub fn motorway(&self, now: f64) -> Option<bool> {
        let valid = self.service.fresh(now, 2.)
            && self.schema_version == 1
            && self.connected
            && !self.session_id.is_empty()
            && !(self.navigation_present && self.off_route)
            && self.lane_present
            && self.road_category_valid
            && self.received_mono_ns > 0
            && (0. ..=10.).contains(&(now - self.received_mono_ns as f64 / 1e9));
        valid.then(|| matches!(self.road_category, 0 | 1))
    }

    pub fn suspended(&self, now: f64) -> bool {
        self.motorway(now).unwrap_or(false)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_fresh_category_required_and_route_departure_cancels() {
        let mut policy = RoadPolicy {
            service: Service {
                seen: true,
                alive: true,
                valid: true,
                receive_time: 20.,
            },
            schema_version: 1,
            connected: true,
            session_id: "route",
            lane_present: true,
            road_category_valid: true,
            received_mono_ns: 19_000_000_000,
            ..RoadPolicy::default()
        };
        assert!(policy.suspended(20.));
        policy.road_category_valid = false;
        assert!(!policy.suspended(20.));
        policy.road_category_valid = true;
        policy.off_route = true;
        assert!(policy.suspended(20.));
        policy.navigation_present = true;
        assert!(!policy.suspended(20.));
        policy.off_route = false;
        assert!(!policy.suspended(22.01));
        assert_eq!(policy.motorway(22.01), None);
        policy.road_category = 3;
        assert_eq!(policy.motorway(20.), Some(false));
        policy.road_category = 1;
        assert_eq!(policy.motorway(20.), Some(true));
    }
}
