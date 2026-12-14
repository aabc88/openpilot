//! Match RouteEngine._external_nav_active for the current cereal schema.
//! Speed-only Carrot events and a cached owner do not transfer route ownership.
pub fn external_navigation(
    navi_live: bool,
    connected: bool,
    man_live: bool,
    route_active: bool,
) -> bool {
    (navi_live && connected) || (man_live && route_active)
}

#[cfg(test)]
mod tests {
    use super::external_navigation;

    #[test]
    fn either_fresh_source_can_own_the_route() {
        assert!(external_navigation(true, true, false, false));
        assert!(external_navigation(false, false, true, true));
        assert!(external_navigation(true, true, true, false));
        assert!(external_navigation(true, false, true, true));
    }

    #[test]
    fn stale_connections_do_not_suppress_guidance() {
        assert!(!external_navigation(false, true, false, true));
        assert!(!external_navigation(true, false, false, true));
        assert!(!external_navigation(false, true, true, false));
        assert!(!external_navigation(true, false, true, false));
    }
}
