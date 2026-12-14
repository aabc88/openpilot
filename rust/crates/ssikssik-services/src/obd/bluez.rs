//! One selected BlueZ device. FFF0 GATT takes precedence over paired SPP.
use super::elm::Link;
use dbus::{
    arg::{PropMap, Variant},
    blocking::{
        stdintf::org_freedesktop_dbus::{ObjectManager, Properties},
        Connection, Proxy,
    },
};
use openpilot_ssikssik::peripherals::c4_variant;
use openpilot_ssikssik_services::{command, Result, Stop};
use rustix::event::{poll, PollFd, PollFlags};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Write},
    os::fd::OwnedFd,
    path::Path,
    time::{Duration, Instant},
};
const ENABLED: &str = "/data/bluetooth/ENABLED";
const DEVICE: &str = "org.bluez.Device1";
const ADAPTER: &str = "org.bluez.Adapter1";
const GATT: &str = "org.bluez.GattCharacteristic1";
const BLE: &str = "0000fff0-0000-1000-8000-00805f9b34fb";
const SPP: &str = "00001101-0000-1000-8000-00805f9b34fb";
const WRITE: &str = "0000fff2-0000-1000-8000-00805f9b34fb";
const NOTIFY: &str = "0000fff1-0000-1000-8000-00805f9b34fb";
type Objects = HashMap<dbus::Path<'static>, HashMap<String, PropMap>>;
fn proxy<'a>(bus: &'a Connection, path: &str, timeout: u64) -> Proxy<'static, &'a Connection> {
    bus.with_proxy("org.bluez", path.to_owned(), Duration::from_secs(timeout))
}
fn objects(bus: &Connection) -> Result<Objects> {
    Ok(proxy(bus, "/", 10).get_managed_objects()?)
}
fn text<'a>(props: &'a PropMap, key: &str) -> &'a str {
    props
        .get(key)
        .and_then(|v| v.0.as_str())
        .unwrap_or_default()
}
fn flag(props: &PropMap, key: &str) -> bool {
    props.get(key).and_then(|v| v.0.as_i64()) == Some(1)
}
fn shared(all: &Objects, adapter: &str, mac: &str) -> bool {
    all.iter().any(|(path, interfaces)| {
        path.starts_with(&format!("{adapter}/"))
            && interfaces.get(DEVICE).is_some_and(|p| {
                !text(p, "Address").eq_ignore_ascii_case(mac)
                    && ["Connected", "Paired", "Trusted"]
                        .iter()
                        .any(|k| flag(p, k))
            })
    })
}
fn classic(props: &PropMap) -> Result<bool> {
    let has = |uuid: &str| {
        props
            .get("UUIDs")
            .and_then(|v| v.0.as_iter())
            .is_some_and(|mut it| {
                it.any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(uuid)))
            })
    };
    if !flag(props, "Paired") || has(BLE) {
        return Ok(false);
    }
    if !has(SPP) {
        return Err("paired, no serial port service (SPP) yet".into());
    }
    Ok(true)
}
fn mac_bytes(mac: &str) -> Result<[u8; 6]> {
    let mut result = [0; 6];
    if mac.len() != 17 || mac.split(':').count() != 6 {
        return Err("invalid dongle address".into());
    }
    for (part, dst) in mac.split(':').zip(&mut result) {
        if part.len() != 2 || !part.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err("invalid dongle address".into());
        }
        *dst = u8::from_str_radix(part, 16)?;
    }
    result.reverse();
    Ok(result)
}
fn rfcomm(mac: &str) -> Result<File> {
    let addr = mac_bytes(mac)?;
    let channel = command(10, "sdptool", &["search", "--bdaddr", mac, "SP"])
        .ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_once("Channel:")?
                .1
                .split_whitespace()
                .next()?
                .parse::<u8>()
                .ok()
        })
        .filter(|c| (1..=30).contains(c))
        .unwrap_or(1);
    // Linux sockaddr_rc is a native family, a little-endian bdaddr, channel and padding.
    #[repr(C)]
    struct Rfcomm {
        family: libc::sa_family_t,
        address: [u8; 6],
        channel: u8,
        pad: u8,
    }
    #[allow(unsafe_code)]
    // SAFETY: try_init supplies zeroed, aligned sockaddr_storage and its writable length.
    // Rfcomm is 10 bytes and all of it is initialised before returning the address.
    let (_, address) = unsafe {
        SockAddr::try_init(|storage, len| {
            storage.cast::<Rfcomm>().write(Rfcomm {
                family: libc::AF_BLUETOOTH as _,
                address: addr,
                channel,
                pad: 0,
            });
            *len = std::mem::size_of::<Rfcomm>() as _;
            Ok(())
        })
    }?;
    let sock = Socket::new(
        Domain::from(libc::AF_BLUETOOTH),
        Type::STREAM,
        Some(Protocol::from(3)),
    )?;
    sock.connect_timeout(&address, Duration::from_secs(15))?;
    sock.set_write_timeout(Some(Duration::from_secs(3)))?;
    Ok(File::from(OwnedFd::from(sock)))
}

fn sudo(args: &[&str], timeout: u32) -> Result<String> {
    let output = command(timeout, "sudo", &[&["-n"][..], args].concat())?;
    if !output.status.success() {
        return Err(format!(
            "{}: {:.80}",
            args[0],
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
#[derive(Default)]
pub struct Radio {
    changed: bool,
    bredr: Option<String>,
}
impl Radio {
    fn restore_classic(&mut self) -> Result<()> {
        if let Some(index) = &self.bredr {
            let run = |key, value| sudo(&["btmgmt", "--index", index, key, value], 3);
            run("power", "off")?;
            let restored = run("bredr", "on");
            run("power", "on")?;
            restored?;
            self.bredr = None;
        }
        Ok(())
    }
    fn le_only(&mut self, adapter: &str) -> Result<()> {
        let index = adapter.rsplit_once("hci").ok_or("adapter index missing")?.1;
        index.parse::<u16>()?;
        let info = sudo(&["btmgmt", "--index", index, "info"], 10)?;
        let settings = info
            .lines()
            .find(|s| s.contains("current settings"))
            .and_then(|s| s.split_once(':'))
            .ok_or("adapter settings missing")?
            .1
            .split_whitespace()
            .collect::<Vec<_>>();
        if settings.contains(&"br/edr") {
            self.bredr = Some(index.into());
            sudo(&["btmgmt", "--index", index, "power", "off"], 10)?;
            sudo(&["btmgmt", "--index", index, "bredr", "off"], 10)?;
        }
        if settings.contains(&"br/edr") || !settings.contains(&"powered") {
            sudo(&["btmgmt", "--index", index, "power", "on"], 10)?;
        }
        Ok(())
    }
    pub fn open<'a>(
        &mut self,
        mac: &str,
        stop: &'a Stop,
        mut status: impl FnMut(&str),
    ) -> Result<Dongle<'a>> {
        if mac.is_empty() {
            self.restore_classic()?;
            return Err("no dongle selected".into());
        }
        mac_bytes(mac)?;
        if c4_variant(Path::new("/")).is_some()
            && (!Path::new("/usr/comma/bluetooth-radio").is_file()
                || !Path::new("/usr/libexec/bluetooth/bluetoothd").is_file())
        {
            return Err("콤마 4 블루투스 지원 OS가 필요합니다".into());
        }
        status("radio");
        let probe = command(10, "sudo", &["-n", "test", "-f", ENABLED])?;
        match probe.status.code() {
            Some(0) => (),
            Some(1) if probe.stderr.is_empty() => self.changed = true,
            _ => return Err("cannot check radio".into()),
        }
        sudo(&["mkdir", "-p", "/data/bluetooth"], 20)?;
        sudo(&["touch", ENABLED], 20)?;
        sudo(&["systemctl", "start", "carrot-bluetooth-radio"], 65)?;
        let bus = Connection::new_system()?;
        let start = Instant::now();
        let (adapter, all) = loop {
            let all = objects(&bus)?;
            let adapter = all
                .iter()
                .filter(|(_, v)| v.contains_key(ADAPTER))
                .map(|(path, _)| path.to_string())
                .min();
            if let Some(a) = adapter {
                break (a, all);
            }
            if stop.requested() || start.elapsed() > Duration::from_secs(10) {
                return Err("no Bluetooth adapter".into());
            }
            stop.wait(Duration::from_millis(500));
        };
        let mut link = Dongle {
            bus,
            stop,
            device: None,
            write: None,
            fd: None,
            name: String::new(),
            mac: mac.to_owned(),
        };
        let picked = |all: &Objects| {
            all.iter().find_map(|(path, interfaces)| {
                let p = interfaces.get(DEVICE)?;
                (path.starts_with(&format!("{adapter}/"))
                    && text(p, "Address").eq_ignore_ascii_case(mac))
                .then(|| path.clone())
            })
        };
        let known = picked(&all);
        if let Some(dev) = known.as_ref() {
            let props = &all[dev][DEVICE];
            if classic(props)? {
                self.restore_classic()?;
                status("connecting");
                link.name = text(props, "Alias").into();
                link.fd = Some(rfcomm(mac)?);
                return Ok(link);
            }
        }
        if !shared(&all, &adapter, mac) {
            self.le_only(&adapter)?;
        }
        let dev = if let Some(path) = known
            .as_ref()
            .filter(|p| flag(&all[*p][DEVICE], "Connected"))
        {
            path.to_string()
        } else {
            status("searching");
            let a = proxy(&link.bus, &adapter, 10);
            if let Some(path) = known.as_ref().filter(|p| !flag(&all[*p][DEVICE], "Paired")) {
                let _: dbus::Result<()> = a.method_call(ADAPTER, "RemoveDevice", (path.clone(),));
            }
            let mut filter = PropMap::new();
            filter.insert("Transport".into(), Variant(Box::new("le".to_owned())));
            let (): () = a.method_call(ADAPTER, "SetDiscoveryFilter", (filter,))?;
            let (): () = a.method_call(ADAPTER, "StartDiscovery", ())?;
            let found = (|| -> Result<String> {
                let start = Instant::now();
                while start.elapsed() < Duration::from_secs(15) && !stop.requested() {
                    let current = objects(&link.bus)?;
                    if let Some(dev) = picked(&current) {
                        if current[&dev][DEVICE].contains_key("RSSI") {
                            return Ok(dev.to_string());
                        }
                    }
                    status("searching");
                    stop.wait(Duration::from_millis(250));
                }
                Err("dongle not advertising (BLE)".into())
            })();
            let _: dbus::Result<()> = a.method_call(ADAPTER, "StopDiscovery", ());
            found?
        };
        link.device = Some(dev.clone());
        let device = proxy(&link.bus, &dev, 20);
        link.name = device.get(DEVICE, "Alias").unwrap_or_default();
        status("connecting");
        if !device.get::<bool>(DEVICE, "Connected")? {
            let (): () = device.method_call(DEVICE, "Connect", ())?;
        }
        let start = Instant::now();
        while !device.get::<bool>(DEVICE, "ServicesResolved")? {
            if start.elapsed() > Duration::from_secs(10) || stop.requested() {
                return Err("GATT services not resolved".into());
            }
            stop.wait(Duration::from_millis(100));
        }
        let current = objects(&link.bus)?;
        let characteristic = |uuid: &str| {
            current
                .iter()
                .find_map(|(path, v)| {
                    (path.starts_with(&format!("{dev}/"))
                        && text(v.get(GATT)?, "UUID").eq_ignore_ascii_case(uuid))
                    .then(|| path.to_string())
                })
                .ok_or("not an FFF0 ELM327")
        };
        link.write = Some(characteristic(WRITE)?);
        let (fd, _mtu): (OwnedFd, u16) = proxy(&link.bus, &characteristic(NOTIFY)?, 10)
            .method_call(GATT, "AcquireNotify", (PropMap::new(),))?;
        link.fd = Some(fd.into());
        Ok(link)
    }
}
impl Drop for Radio {
    fn drop(&mut self) {
        if let Err(e) = self.restore_classic() {
            eprintln!("BR/EDR restore: {e}");
        }
        if self.changed {
            for args in [
                ["rm", "-f", ENABLED],
                ["systemctl", "stop", "carrot-bluetooth-radio"],
                ["systemctl", "stop", "bluetooth"],
            ] {
                if let Err(e) = sudo(&args, 5) {
                    eprintln!("radio restore: {e}");
                }
            }
        }
    }
}

pub struct Dongle<'a> {
    bus: Connection,
    stop: &'a Stop,
    device: Option<String>,
    write: Option<String>,
    fd: Option<File>,
    pub name: String,
    pub mac: String,
}
impl Drop for Dongle<'_> {
    fn drop(&mut self) {
        self.fd.take();
        if let Some(dev) = self.device.take() {
            if let Ok(bus) = Connection::new_system() {
                let _: dbus::Result<()> =
                    proxy(&bus, &dev, 3).method_call(DEVICE, "Disconnect", ());
            }
        }
    }
}
fn read(fd: &mut File, wait: Duration) -> Result<Option<Vec<u8>>> {
    let mut fds = [PollFd::new(fd, PollFlags::IN)];
    if poll(&mut fds, Some(&wait.try_into()?))? == 0 {
        return Ok(None);
    }
    let mut bytes = vec![0; 1024];
    let n = fd.read(&mut bytes)?;
    if n == 0 {
        return Err("dongle disconnected".into());
    }
    bytes.truncate(n);
    Ok(Some(bytes))
}
impl Link for Dongle<'_> {
    fn drain(&mut self) -> Result<()> {
        let fd = self.fd.as_mut().ok_or("dongle closed")?;
        let start = Instant::now();
        while read(fd, Duration::ZERO)?.is_some() {
            if self.stop.requested() || start.elapsed() > Duration::from_millis(100) {
                return Err("dongle busy".into());
            }
        }
        Ok(())
    }
    fn cmd(&mut self, command: &str, wait: Duration) -> Result<String> {
        if command != super::elm::CLEAR {
            self.drain()?;
        }
        if self.stop.requested() {
            return Err("interrupted".into());
        }
        let fd = self.fd.as_mut().ok_or("dongle closed")?;
        let bytes = format!("{command}\r").into_bytes();
        if let Some(path) = &self.write {
            let mut options = PropMap::new();
            options.insert("type".into(), Variant(Box::new("command".to_owned())));
            let (): () =
                proxy(&self.bus, path, 3).method_call(GATT, "WriteValue", (bytes, options))?;
        } else {
            fd.write_all(&bytes)?;
        }
        let mut data = vec![];
        let start = Instant::now();
        while !data.contains(&b'>') {
            if self.stop.requested() {
                return Err("interrupted".into());
            }
            if data.len() > 16384 {
                return Err("oversize ELM reply".into());
            }
            if start.elapsed() >= wait {
                if command.starts_with("ATSH") || command.starts_with("ATCRA") {
                    return Err(format!("진단 대상 설정 실패 {command} timeout").into());
                }
                break;
            }
            if let Some(bytes) = read(
                fd,
                wait.saturating_sub(start.elapsed())
                    .min(Duration::from_millis(100)),
            )? {
                data.extend(bytes);
            }
        }
        Ok(String::from_utf8_lossy(&data)
            .replace('\r', " ")
            .replace('>', "")
            .trim()
            .to_owned())
    }
}

#[test]
fn prefers_paired_ble_and_protects_shared_adapter() {
    let mut p = PropMap::new();
    p.insert("Paired".into(), Variant(Box::new(true)));
    assert!(classic(&p).is_err());
    p.insert("UUIDs".into(), Variant(Box::new(vec![SPP.to_string()])));
    assert!(classic(&p).unwrap());
    p.insert(
        "UUIDs".into(),
        Variant(Box::new(vec![SPP.to_string(), BLE.to_string()])),
    );
    assert!(!classic(&p).unwrap());
    p.insert(
        "Address".into(),
        Variant(Box::new("AA:BB:CC:DD:EE:FF".to_string())),
    );
    let all = HashMap::from([(
        dbus::Path::new("/org/bluez/hci0/dev_AA").unwrap(),
        HashMap::from([(DEVICE.to_owned(), p)]),
    )]);
    assert!(shared(&all, "/org/bluez/hci0", "00:11:22:33:44:55"));
    assert!(!shared(&all, "/org/bluez/hci0", "AA:BB:CC:DD:EE:FF"));
    assert_eq!(
        mac_bytes("AA:BB:CC:DD:EE:FF").unwrap(),
        [255, 238, 221, 204, 187, 170]
    );
    assert!(mac_bytes("00:aa:bb:cc:dd").is_err());
}
