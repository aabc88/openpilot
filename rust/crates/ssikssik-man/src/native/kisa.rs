use crate::{
    native::{
        actor::{Action, Handle},
        config::Config,
    },
    serv::CarrotServ,
    Error,
};
use std::{collections::BTreeMap, net::UdpSocket, sync::atomic::Ordering, thread, time::Duration};

#[derive(Clone, Debug)]
enum Value {
    Integer(i64),
    Text(String),
}
#[derive(Clone, Debug)]
pub struct Kisa {
    values: BTreeMap<String, Value>,
}
fn parse(bytes: &[u8]) -> Kisa {
    let mut values = BTreeMap::new();
    if let Ok(text) = std::str::from_utf8(bytes) {
        for part in text.split('/') {
            if let Some((key, value)) = part.split_once(':') {
                let value = value
                    .trim()
                    .parse::<i64>()
                    .map(Value::Integer)
                    .unwrap_or_else(|_| Value::Text(value.into()));
                values.insert(key.into(), value);
            }
        }
    }
    Kisa { values }
}

pub fn apply_kisa(
    serv: &mut CarrotServ,
    data: Kisa,
    params: &openpilot_params::Params,
) -> Result<(), Error> {
    if crate::wire::external_route_connected(serv) {
        // c5bbdfd8f: a connected Carrot route app owns speed and guidance.
        return Ok(());
    }
    serv.nav.active_kisa_count = 100;
    // Waze values are converted once and kept, so read IsMetric live instead
    // of using the setting cached between periodic refreshes.
    serv.settings.is_metric = params.get_bool("IsMetric")?;
    if let Some(value) = data.values.get("kisawazeroadspdlimit") {
        let Value::Integer(limit) = value else {
            return Err(Error::Contract("KISA road limit is not numeric"));
        };
        let limit = num_traits::ToPrimitive::to_f64(limit)
            .ok_or(Error::Contract("KISA speed conversion"))?;
        if limit > 0. {
            serv.nav.road_limit = if serv.settings.is_metric {
                limit
            } else {
                limit * 1.609344
            };
        }
    }
    if let Some(value) = data.values.get("kisawazeroadname") {
        serv.nav.road_name = match value {
            Value::Integer(value) => value.to_string(),
            Value::Text(value) => value.clone(),
        };
    }
    if let (Some(report), Some(distance)) = (
        data.values.get("kisawazereportid"),
        data.values.get("kisawazealertdist"),
    ) {
        let (Value::Text(report), Value::Text(distance)) = (report, distance) else {
            return Err(Error::Contract("KISA report and distance must be text"));
        };
        let distance = distance.to_lowercase();
        let digits: String = distance
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(char::is_ascii_digit)
            .collect();
        let distance = digits.parse::<i64>().unwrap_or(0);
        let distance = num_traits::ToPrimitive::to_f64(&distance).unwrap_or(0.);
        let distance = if serv.settings.is_metric {
            distance
        } else {
            (distance * 0.3048).trunc()
        };
        let kind = if report.contains("camera") {
            101
        } else if report.contains("police") {
            100
        } else {
            -1
        };
        if kind >= 0 {
            serv.nav.speed_limit = if serv.nav.road_limit > 0. {
                serv.nav.road_limit * serv.settings.safety_factor
            } else {
                0.
            };
            serv.nav.speed_distance = distance;
            serv.nav.speed_type = kind;
        }
    }
    Ok(())
}

pub fn run(config: Config, handle: Handle) {
    while !handle.stop.load(Ordering::Relaxed) {
        let result = (|| {
            let socket = UdpSocket::bind((config.bind, config.kisa_port))?;
            socket.set_broadcast(true)?;
            socket.set_read_timeout(Some(Duration::from_secs(10)))?;
            while !handle.stop.load(Ordering::Relaxed) {
                let mut bytes = [0; 4096];
                match socket.recv_from(&mut bytes) {
                    Ok((0, _)) => break,
                    Ok((length, _)) => {
                        if let Err(error) = handle.call(Action::Kisa(parse(&bytes[..length]))) {
                            eprintln!("carrot_man KISA data: {error}");
                        }
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        thread::sleep(Duration::from_secs(1))
                    }
                    Err(error) => return Err(Error::Io(error)),
                }
            }
            Ok::<_, Error>(())
        })();
        if let Err(error) = result {
            eprintln!("carrot_man KISA retry: {error}");
            thread::sleep(Duration::from_secs(2));
        } else {
            thread::sleep(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{apply_kisa, parse};
    use crate::serv::{settings::Settings, CarrotServ};
    use openpilot_params::Params;

    fn test_serv() -> CarrotServ {
        let settings: Settings = serde_json::from_value(serde_json::json!({
            "bump_speed": 0., "bump_time": 0., "bump_end_distance": 0.,
            "control_end": 0., "rear_hold_distance": 0., "control_mode": 2,
            "vehicle_can_control": 0, "school_control": false, "camera_control_mode": 0,
            "safety_factor": 1., "deceleration": 1., "countdown_mode": 0,
            "turn_speed_mode": 0, "map_turn_factor": 1., "auto_turn_speed": 30.,
            "auto_turn_map_change": 0, "auto_turn_control": 0, "auto_turn_end": 5.,
            "curve_lower_limit": 20., "is_metric": true, "road_limit_offset": 0.,
            "curve_factor": 1., "language": "en"
        }))
        .unwrap();
        CarrotServ::new(settings)
    }

    #[test]
    fn kisa_refreshes_is_metric_live_from_params_for_waze_conversions() {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "d").unwrap();
        params.put("IsMetric", b"0").unwrap();

        let mut serv = test_serv();
        assert!(serv.settings.is_metric);
        let data = parse(b"kisawazeroadspdlimit:40/kisawazereportid:camera/kisawazealertdist:300 ft");
        apply_kisa(&mut serv, data, &params).unwrap();
        assert!(!serv.settings.is_metric);
        assert!((serv.nav.road_limit - 40. * 1.609344).abs() < 1e-6);
        assert_eq!(serv.nav.speed_distance, (300. * 0.3048_f64).trunc());
        assert_eq!(serv.nav.speed_type, 101);

        // Toggle back to metric live without calling Settings::read.
        params.put("IsMetric", b"1").unwrap();
        let data = parse(b"kisawazeroadspdlimit:60/kisawazereportid:police/kisawazealertdist:200 m");
        apply_kisa(&mut serv, data, &params).unwrap();
        assert!(serv.settings.is_metric);
        assert_eq!(serv.nav.road_limit, 60.);
        assert_eq!(serv.nav.speed_distance, 200.);
        assert_eq!(serv.nav.speed_type, 100);

        // Connected external route owns navigation and ignores KISA packets.
        serv.navi_active = true;
        params.put("IsMetric", b"0").unwrap();
        let data = parse(b"kisawazeroadspdlimit:90");
        apply_kisa(&mut serv, data, &params).unwrap();
        assert!(serv.settings.is_metric);
        assert_eq!(serv.nav.road_limit, 60.);
    }
}
