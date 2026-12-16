use crate::{
    binary::Cursor,
    layouts::gps::{How, Subframe1, Subframe2, Subframe3},
    Error,
};
use openpilot_cereal::log_capnp::ublox_gnss;
use std::collections::BTreeMap;

fn header(data: &[u8]) -> Result<(How, Cursor<'_>), Error> {
    let mut cursor = Cursor::new(data);
    if cursor.u8()? != 0x8b {
        return Err(Error::Malformed("GPS preamble"));
    }
    cursor.skip(2)?;
    Ok((How::read(&mut cursor)?, cursor))
}
pub fn ephemeris(
    caches: &mut BTreeMap<u8, BTreeMap<u8, Vec<u8>>>,
    sv: u8,
    words: &[u32],
    gnss: ublox_gnss::Builder<'_>,
) -> Result<bool, Error> {
    if words.len() != 10 {
        return Ok(false);
    }
    let mut bytes = Vec::with_capacity(30);
    for word in words {
        bytes.extend_from_slice(&(word >> 6).to_be_bytes()[1..]);
    }
    let (how, mut cursor) = header(&bytes)?;
    let id = match how.subframe_id {
        1 => {
            Subframe1::read(&mut cursor)?;
            1
        }
        2 => {
            Subframe2::read(&mut cursor)?;
            2
        }
        3 => {
            Subframe3::read(&mut cursor)?;
            3
        }
        _ => return Ok(false),
    };
    let cache = caches.entry(sv).or_default();
    cache.insert(id, bytes);
    if cache.len() != 3 {
        return Ok(false);
    }
    let data = |id| {
        cache
            .get(&id)
            .map(Vec::as_slice)
            .ok_or(Error::Malformed("GPS cache"))
    };
    let (h1, mut r1) = header(data(1)?)?;
    let (h2, mut r2) = header(data(2)?)?;
    let (_, mut r3) = header(data(3)?)?;
    let s1 = Subframe1::read(&mut r1)?;
    let s2 = Subframe2::read(&mut r2)?;
    let s3 = Subframe3::read(&mut r3)?;
    let mut out = gnss.init_ephemeris();
    let mut week = s1.week_no + 1024;
    if week < 1877 {
        week += 1024;
    }
    if s2.t_oe == 0 && h2.tow_count * 6 >= 604800 - 7200 {
        week += 1;
    }
    let week = u16::try_from(week).map_err(|_| Error::Malformed("GPS week"))?;
    #[expect(
        clippy::approx_constant,
        reason = "source GPS ICD pi constant differs from std::f64::consts::PI"
    )]
    let pi = 3.1415926535898;
    out.set_sv_id(u16::from(sv));
    out.set_tgd(f64::from(s1.t_gd) * 2f64.powi(-31));
    out.set_toc(f64::from(s1.t_oc) * 2f64.powi(4));
    out.set_af2(f64::from(s1.af_2) * 2f64.powi(-55));
    out.set_af1(f64::from(s1.af_1) * 2f64.powi(-43));
    out.set_af0(
        (f64::from(s1.af_0_value) - if s1.af_0_sign { f64::from(1 << 21) } else { 0. })
            * 2f64.powi(-31),
    );
    out.set_sv_health(f64::from(s1.sv_health));
    out.set_tow_count(h1.tow_count);
    out.set_crs(f64::from(s2.c_rs) * 2f64.powi(-5));
    out.set_delta_n(f64::from(s2.delta_n) * 2f64.powi(-43) * pi);
    out.set_m0(f64::from(s2.m_0) * 2f64.powi(-31) * pi);
    out.set_cuc(f64::from(s2.c_uc) * 2f64.powi(-29));
    out.set_ecc(f64::from(s2.e) * 2f64.powi(-33));
    out.set_cus(f64::from(s2.c_us) * 2f64.powi(-29));
    out.set_a((f64::from(s2.sqrt_a) * 2f64.powi(-19)).powf(2.0));
    out.set_toe(f64::from(s2.t_oe) * 2f64.powi(4));
    out.set_cic(f64::from(s3.c_ic) * 2f64.powi(-29));
    out.set_omega0(f64::from(s3.omega_0) * 2f64.powi(-31) * pi);
    out.set_cis(f64::from(s3.c_is) * 2f64.powi(-29));
    out.set_i0(f64::from(s3.i_0) * 2f64.powi(-31) * pi);
    out.set_crc(f64::from(s3.c_rc) * 2f64.powi(-5));
    out.set_omega(f64::from(s3.omega) * 2f64.powi(-31) * pi);
    out.set_omega_dot(
        (f64::from(s3.omega_dot_value)
            - if s3.omega_dot_sign {
                f64::from(1 << 23)
            } else {
                0.
            })
            * 2f64.powi(-43)
            * pi,
    );
    out.set_iode(f64::from(s3.iode));
    out.set_i_dot(
        (f64::from(s3.idot_value) - if s3.idot_sign { f64::from(1 << 13) } else { 0. })
            * 2f64.powi(-43)
            * pi,
    );
    out.set_toe_week(week);
    out.set_toc_week(week);
    cache.clear();
    Ok(s1.iodc_lsb == s2.iode && s2.iode == s3.iode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use capnp::message::Builder;

    fn pack_words(bytes: &[u8; 30]) -> [u32; 10] {
        let mut words = [0_u32; 10];
        for (word, chunk) in words.iter_mut().zip(bytes.chunks_exact(3)) {
            *word = u32::from_be_bytes([0, chunk[0], chunk[1], chunk[2]]) << 6;
        }
        words
    }

    fn make_subframe(subframe_id: u32, tow_count: u32) -> [u8; 30] {
        let mut bytes = [0_u8; 30];
        bytes[0] = 0x8b;
        let how = ((tow_count & 0x1_ffff) << 7) | ((subframe_id & 7) << 2);
        bytes[3..6].copy_from_slice(&how.to_be_bytes()[1..]);
        bytes
    }

    fn subframe1(tow_count: u32, week_no: u16, iodc_lsb: u8) -> [u32; 10] {
        let mut bytes = make_subframe(1, tow_count);
        bytes[6..8].copy_from_slice(&((week_no & 0x3ff) << 6).to_be_bytes());
        bytes[21] = iodc_lsb;
        pack_words(&bytes)
    }

    fn subframe2(tow_count: u32, iode: u8, t_oe: u16) -> [u32; 10] {
        let mut bytes = make_subframe(2, tow_count);
        bytes[6] = iode;
        bytes[27..29].copy_from_slice(&t_oe.to_be_bytes());
        pack_words(&bytes)
    }

    fn subframe3(tow_count: u32, iode: u8) -> [u32; 10] {
        let mut bytes = make_subframe(3, tow_count);
        bytes[27] = iode;
        pack_words(&bytes)
    }

    #[test]
    fn ephemeris_discards_mismatched_iodc_and_iode_and_clears_cache() -> Result<(), Error> {
        let mut caches = BTreeMap::new();
        let sv = 7;

        let mut builder = Builder::new_default();
        assert!(!ephemeris(
            &mut caches,
            sv,
            &subframe1(100, 200, 0x11),
            builder.init_root(),
        )?);
        let mut builder = Builder::new_default();
        assert!(!ephemeris(
            &mut caches,
            sv,
            &subframe2(101, 0x22, 100),
            builder.init_root(),
        )?);
        let mut builder = Builder::new_default();
        assert!(!ephemeris(
            &mut caches,
            sv,
            &subframe3(102, 0x22),
            builder.init_root(),
        )?);
        assert!(caches[&sv].is_empty());

        // Mismatch between subframe 2 and subframe 3 IODE is also discarded.
        let mut builder = Builder::new_default();
        assert!(!ephemeris(
            &mut caches,
            sv,
            &subframe1(100, 200, 0x33),
            builder.init_root(),
        )?);
        let mut builder = Builder::new_default();
        assert!(!ephemeris(
            &mut caches,
            sv,
            &subframe2(101, 0x33, 100),
            builder.init_root(),
        )?);
        let mut builder = Builder::new_default();
        assert!(!ephemeris(
            &mut caches,
            sv,
            &subframe3(102, 0x44),
            builder.init_root(),
        )?);
        assert!(caches[&sv].is_empty());
        Ok(())
    }

    #[test]
    fn ephemeris_handles_week_number_and_week_boundary_rollovers() -> Result<(), Error> {
        let cases = [
            // 10-bit rollover: 200 + 1024 = 1224 (< 1877) -> +1024 = 2248
            (200_u16, 100_u16, 100_u32, 2248_u16),
            // No 10-bit rollover, but t_oe == 0 near end of week -> +1
            (900, 0, (604_800 - 7200) / 6, 1925),
            // Both 10-bit rollover and week-boundary rollover
            (200, 0, 100_000, 2249),
        ];

        for (week_no, t_oe, tow_count, expected_week) in cases {
            let mut caches = BTreeMap::new();
            let mut builder = Builder::new_default();
            assert!(!ephemeris(
                &mut caches,
                7,
                &subframe1(tow_count, week_no, 42),
                builder.init_root(),
            )?);
            let mut builder = Builder::new_default();
            assert!(!ephemeris(
                &mut caches,
                7,
                &subframe2(tow_count, 42, t_oe),
                builder.init_root(),
            )?);
            let mut builder = Builder::new_default();
            assert!(ephemeris(
                &mut caches,
                7,
                &subframe3(tow_count, 42),
                builder.init_root(),
            )?);
            assert!(caches[&7].is_empty());

            let root = builder.get_root_as_reader::<ublox_gnss::Reader<'_>>()?;
            let Ok(ublox_gnss::Which::Ephemeris(eph)) = root.which() else {
                panic!("expected GPS ephemeris");
            };
            let eph = eph?;
            assert_eq!(eph.get_sv_id(), 7);
            assert_eq!(eph.get_iode(), 42.0);
            assert_eq!(eph.get_toe_week(), expected_week);
            assert_eq!(eph.get_toc_week(), expected_week);
        }
        Ok(())
    }
}
