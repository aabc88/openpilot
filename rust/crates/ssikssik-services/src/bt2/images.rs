use super::Result;
use openpilot_agnos::{
    cache,
    decompress::{self, Decompressor},
    manifest::{partition_path, slot_suffix, Partition, Paths},
    Observer,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub const BT2: &str = "tools/agnos/c4_bluetooth/agnos-bt2.json";
const STOCK: &str = "openpilot/system/hardware/tici/agnos-stock-20.8.json";
const BT2_HASH: &str = "86355acb1d654138735bcda8b56450b6d6bf3fb162e03507a398f663e1b62800";
const STOCK_HASH: &str = "71cdcf57409d967fa585c29ad9448483255b821e9cf85170dfc1c25fa49bc806";
pub fn manifests() -> Result<(Vec<Partition>, Vec<Partition>)> {
    fn load(path: &str, hash: &str) -> Result<Vec<Partition>> {
        #[cfg(test)]
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .join(path);
        let raw = fs::read(path)?;
        if format!("{:x}", Sha256::digest(&raw)) != hash {
            return Err("이미지 목록 체크섬 오류".into());
        }
        Ok(serde_json::from_slice(&raw)?)
    }
    Ok((load(STOCK, STOCK_HASH)?, load(BT2, BT2_HASH)?))
}
fn digest(file: &mut File, size: u64) -> Result<String> {
    let mut hasher = Sha256::new();
    if io::copy(&mut file.take(size), &mut hasher)? != size {
        return Err("이미지 길이 부족".into());
    }
    Ok(format!("{:x}", hasher.finalize()))
}
pub fn matches(paths: &Paths, slot: u32, parts: &[Partition]) -> Result<bool> {
    for p in parts {
        // Never open the running OS or a bootloader writable. Ignore OTA markers.
        let mut f = File::open(partition_path(paths, slot, p)?)?;
        if digest(&mut f, p.size()?)? != p.raw_hash()? {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn previous(paths: &Paths, slot: u32, stock: &[Partition]) -> Result<&'static str> {
    let mut prior = stock[5..].to_vec();
    if matches(paths, slot, &prior)? {
        return Ok("20.8");
    }
    prior[0].size = Some(44640256);
    prior[0].hash_raw =
        Some("caedc5996d12d8dcbbbd9c24253f9b427d26634982c1ace1f570f22ba06fcd92".into());
    prior[1].hash_raw =
        Some("d479c8548729858ac1bdfeef157916e4bd71ed5b404b77fef69fbc679a890661".into());
    if matches(paths, slot, &prior)? {
        return Ok("20.8-ssikssik-bt1");
    }
    Err("복귀 가능한 20.8 또는 bt1 이미지 쌍이 없습니다".into())
}
pub struct Target(HashMap<String, (PathBuf, u64)>);
impl Target {
    pub fn verify(
        paths: &Paths,
        active: u32,
        stock: &[Partition],
        parts: &[Partition],
    ) -> Result<Self> {
        let mounts = fs::read_to_string("/proc/self/mountinfo")?;
        let mut seen = HashSet::new();
        let mut targets = HashMap::new();
        for slot in [active, 1 - active] {
            for p in stock[..5].iter().chain(parts) {
                let path = partition_path(paths, slot, p)?.canonicalize()?;
                let meta = path.metadata()?;
                let id = meta.rdev();
                let label = format!("PARTNAME={}{}", p.name, slot_suffix(slot)?);
                let sys =
                    Path::new("/sys/class/block").join(path.file_name().ok_or("장치 이름 누락")?);
                let sectors = fs::read_to_string(sys.join("size"))?
                    .trim()
                    .parse::<u64>()?;
                if !meta.file_type().is_block_device()
                    || !seen.insert(id)
                    || !fs::read_to_string(sys.join("uevent"))?
                        .lines()
                        .any(|l| l == label)
                    || sectors.checked_mul(512).ok_or("장치 크기 오류")?
                        < p.size()? + if p.full_check { 0 } else { 64 }
                {
                    return Err(format!("파티션 검증 실패 {label}").into());
                }
                if slot != active {
                    let number = format!("{}:{}", rustix::fs::major(id), rustix::fs::minor(id));
                    if mounts
                        .lines()
                        .any(|l| l.split_whitespace().nth(2) == Some(&number))
                    {
                        return Err("사용 중인 파티션".into());
                    }
                    if matches!(p.name.as_str(), "boot" | "system") {
                        targets.insert(p.name.clone(), (path, id));
                    }
                }
            }
            if !matches(paths, slot, &stock[..5])? {
                return Err("공식 20.8 부트로더 검증 실패".into());
            }
        }
        Ok(Self(targets))
    }
    fn writer(&self, p: &Partition) -> Result<File> {
        let (path, id) = self.0.get(&p.name).ok_or("기록 대상 오류")?;
        // The layout check can predate a long download. Refuse a newly mounted
        // block device or a substituted symlink at the point of opening.
        let file = File::options()
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_EXCL)
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.file_type().is_block_device() || meta.rdev() != *id {
            return Err("기록 장치 변경".into());
        }
        Ok(file)
    }
    pub fn clear_marker(&self, p: &Partition) -> Result<()> {
        if !p.full_check {
            let mut file = self.writer(p)?;
            file.seek(SeekFrom::Start(p.size()?))?;
            file.write_all(&[0; 64])?;
            file.sync_all()?;
        }
        Ok(())
    }
    pub fn write(&self, p: &Partition, cache: Cached) -> Result<()> {
        self.clear_marker(p)?;
        let mut out = self.writer(p)?;
        extract(&mut out, p, cache.file)?;
        out.sync_all()?;
        fs::remove_file(cache.path)?;
        Ok(())
    }
}
fn extract(out: &mut impl Write, p: &Partition, file: File) -> Result<()> {
    let mut source = Decompressor::from_source(Box::new(file), None)?;
    let mut raw = Sha256::new();
    let total = p.size()?;
    let mut left = total;
    let mut last_percent = 0;
    decompress::extract(&mut source, p.sparse, |bytes| {
        left = left
            .checked_sub(bytes.len() as u64)
            .ok_or_else(|| openpilot_agnos::Error::Contract("image too large".into()))?;
        out.write_all(bytes)?;
        raw.update(bytes);
        let percent = (total - left) * 100 / total.max(1);
        if percent != last_percent {
            println!("Installing {}: {percent}", p.name);
            last_percent = percent;
        }
        Ok(())
    })?;
    if left != 0 || format!("{:x}", raw.finalize()) != p.raw_hash()? || source.hash_hex() != p.hash
    {
        return Err("압축 해제 검증 실패".into());
    }
    Ok(())
}
struct Progress;
impl Observer for Progress {
    fn log(&mut self, _: &str, text: &str) {
        eprintln!("{text}");
    }
    fn progress(&mut self, stage: &str, pct: i64) {
        if pct % 10 == 0 {
            eprintln!("{stage} {pct}%");
        }
    }
    fn sleep(&mut self, s: u64) {
        std::thread::sleep(std::time::Duration::from_secs(s));
    }
}
pub struct Cached {
    file: File,
    path: PathBuf,
}
pub fn download(paths: &Paths, p: &Partition) -> Result<Cached> {
    let path = cache::download(paths, p, &mut Progress)?.ok_or("압축 이미지 누락")?;
    let mut file = File::open(&path)?;
    let size = file.metadata()?.len();
    if Some(size) != p.compressed_size || Some(digest(&mut file, size)?) != p.compressed_hash {
        return Err("다운로드 검증 실패".into());
    }
    file.rewind()?;
    Ok(Cached { file, path })
}
#[test]
fn pinned_manifest_and_readback() {
    let (stock, bt2) = manifests().unwrap();
    assert_eq!(stock.len(), 7);
    assert_eq!(
        bt2.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        ["boot", "system"]
    );
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths {
        partitions: dir.path().into(),
        ..Paths::default()
    };
    let mut part = bt2[0].clone();
    part.size = Some(3);
    part.hash_raw = Some(format!("{:x}", Sha256::digest(b"abc")));
    let path = dir.path().join("boot_a");
    fs::write(&path, b"abcOTA marker").unwrap();
    assert!(matches(&paths, 0, &[part.clone()]).unwrap());
    fs::write(&path, b"bad").unwrap();
    assert!(!matches(&paths, 0, &[part.clone()]).unwrap());
    fs::write(&path, b"ab").unwrap();
    assert!(matches(&paths, 0, &[part]).is_err());
}

#[test]
fn extract_limits_size_and_checks_both_digests() {
    let mut part = manifests().unwrap().1[0].clone();
    part.hash = format!("{:x}", Sha256::digest(b"abc"));
    part.hash_raw = Some(part.hash.clone());
    let compressed=hex::decode("fd377a585a000004e6d6b4460200210116000000742fe5a301000261626300002776271a4a09d82c00011b030b2fb9101fb6f37d010000000004595a").unwrap();
    let run = |part: &Partition| {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&compressed).unwrap();
        file.rewind().unwrap();
        let mut data = vec![];
        let result = extract(&mut data, part, file);
        (result, data)
    };
    part.size = Some(2);
    let (result, data) = run(&part);
    assert!(result.is_err() && data.len() <= 2);
    part.size = Some(4);
    assert!(run(&part).0.is_err());
    part.size = Some(3);
    let (result, data) = run(&part);
    result.unwrap();
    assert_eq!(data, b"abc");
    part.hash.clear();
    assert!(run(&part).0.is_err());
    part.hash = part.hash_raw.take().unwrap();
    part.hash_raw = Some(String::new());
    assert!(run(&part).0.is_err());
}
