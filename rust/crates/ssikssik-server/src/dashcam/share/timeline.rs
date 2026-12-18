//! The browser plays the copied MP4, which can have an audio lead-in or a
//! different timebase than the encoder. Only accept one-to-one video edits.
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

fn word(data: &[u8], pos: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(pos..pos + 4)?.try_into().ok()?))
}
fn wide(data: &[u8], pos: usize) -> Option<u64> {
    Some(u64::from_be_bytes(data.get(pos..pos + 8)?.try_into().ok()?))
}

fn header(data: &[u8], remaining: u64) -> Option<(u64, u64)> {
    let (size, skip) = match word(data, 0)? {
        0 => (remaining, 8),
        1 => (wide(data, 8)?, 16),
        size => (u64::from(size), 8),
    };
    (size >= skip && size <= remaining).then_some((size, skip))
}

fn boxes<'a>(mut data: &'a [u8], name: &'static [u8; 4]) -> impl Iterator<Item = &'a [u8]> {
    std::iter::from_fn(move || loop {
        let (size, skip) = header(data, data.len() as u64)?;
        let (current, rest) = data.split_at(size as usize);
        data = rest;
        if &current[4..8] == name {
            return Some(&current[skip as usize..]);
        }
    })
}
fn field<'a>(data: &'a [u8], name: &'static [u8; 4]) -> Option<&'a [u8]> {
    boxes(data, name).next()
}

fn table(data: &[u8], frames: usize, signed: bool) -> Option<Vec<i64>> {
    let count = word(data, 4)? as usize;
    if count > frames {
        return None;
    }
    let mut values = Vec::with_capacity(frames);
    for i in 0..count {
        let n = word(data, 8 + 8 * i)? as usize;
        if n > frames - values.len() {
            return None;
        }
        let value = word(data, 12 + 8 * i)?;
        let value = if signed {
            i64::from(value as i32)
        } else {
            i64::from(value)
        };
        values.extend(std::iter::repeat_n(value, n));
    }
    (values.len() == frames).then_some(values)
}

// Empty edits delay the video. A second media edit, a non-unit rate or
// an edit hiding any sample would invalidate the selected frame numbers.
fn edits(track: &[u8]) -> Option<(f64, i64, f64)> {
    let Some(edts) = field(track, b"edts") else {
        return Some((0., 0, 0.));
    };
    let data = field(edts, b"elst")?;
    let count = word(data, 4)? as usize;
    if !(1..=64).contains(&count) {
        return None;
    }
    let mut wait = 0.;
    for i in 0..count {
        let (duration, media, rate) = match data[0] {
            0 => {
                let pos = 8 + 12 * i;
                (
                    f64::from(word(data, pos)?),
                    i64::from(word(data, pos + 4)? as i32),
                    word(data, pos + 8)?,
                )
            }
            1 => {
                let pos = 8 + 20 * i;
                (
                    wide(data, pos)? as f64,
                    wide(data, pos + 8)? as i64,
                    word(data, pos + 16)?,
                )
            }
            _ => return None,
        };
        if media == -1 {
            wait += duration;
        } else if i + 1 == count && rate == 65536 && media >= 0 {
            return Some((wait, media, duration));
        } else {
            return None;
        }
    }
    None
}

fn parse(movie: &[u8], frames: usize) -> Option<Vec<f64>> {
    if !(1..=3600).contains(&frames) {
        return None;
    }
    let mvhd = field(movie, b"mvhd")?;
    let (scale, length) = match *mvhd.first()? {
        0 => (word(mvhd, 12)?, u64::from(word(mvhd, 16)?)),
        1 => (word(mvhd, 20)?, wide(mvhd, 24)?),
        _ => return None,
    };
    let scale = f64::from(scale);
    if scale == 0. || length as f64 / scale > 180. {
        return None;
    }
    let (track, media) = boxes(movie, b"trak").find_map(|t| {
        let m = field(t, b"mdia")?;
        (field(m, b"hdlr")?.get(8..12)? == b"vide").then_some((t, m))
    })?;
    let mdhd = field(media, b"mdhd")?;
    let rate = f64::from(word(
        mdhd,
        match *mdhd.first()? {
            0 => 12,
            1 => 20,
            _ => return None,
        },
    )?);
    if rate == 0. {
        return None;
    }
    let samples = field(field(media, b"minf")?, b"stbl")?;
    let sizes = field(samples, b"stsz").or_else(|| field(samples, b"stz2"))?;
    if word(sizes, 8)? as usize != frames {
        return None;
    }
    let deltas = table(field(samples, b"stts")?, frames, false)?;
    let offsets = match field(samples, b"ctts") {
        Some(t) => table(t, frames, true)?,
        None => vec![0; frames],
    };
    let (wait, start, duration) = edits(track)?;
    let mut times = Vec::with_capacity(frames);
    let mut decode_time = 0;
    for (delta, offset) in deltas.into_iter().zip(offsets) {
        let relative = (decode_time + offset).checked_sub(start)?;
        let t = wait / scale + relative as f64 / rate;
        if relative < 0
            || (duration > 0. && relative as f64 >= duration * rate / scale)
            || times.last().is_some_and(|prev| t <= *prev)
        {
            return None;
        }
        times.push(t);
        decode_time += delta;
    }
    (times[0] < 30.).then_some(times)
}

pub(super) fn read(path: &Path, frames: usize) -> Option<Vec<f64>> {
    let mut file = File::open(path).ok()?;
    let end = file.metadata().ok()?.len();
    let mut pos = 0;
    let mut head = [0; 16];
    while end - pos >= 8 {
        file.seek(SeekFrom::Start(pos)).ok()?;
        let n = (end - pos).min(16) as usize;
        file.read_exact(&mut head[..n]).ok()?;
        let (size, skip) = header(&head[..n], end - pos)?;
        if &head[4..8] == b"moov" {
            if size > 16 * 1024 * 1024 {
                return None;
            }
            file.seek(SeekFrom::Start(pos + skip)).ok()?;
            let mut movie = vec![0; (size - skip) as usize];
            file.read_exact(&mut movie).ok()?;
            return parse(&movie, frames);
        }
        pos += size;
    }
    None
}
