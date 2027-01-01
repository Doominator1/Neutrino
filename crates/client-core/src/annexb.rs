//! NVENC emits HEVC in Annex-B (start codes). VideoToolbox wants each NAL
//! prefixed with its 4-byte big-endian length, and the parameter sets
//! (VPS/SPS/PPS) handed over separately to build the format description.

pub const NAL_VPS: u8 = 32;
pub const NAL_SPS: u8 = 33;
pub const NAL_PPS: u8 = 34;
pub const NAL_AUD: u8 = 35;
pub const NAL_SEI_PREFIX: u8 = 39;
pub const NAL_SEI_SUFFIX: u8 = 40;

/// Byte ranges of an access unit's parameter sets, into the source buffer.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ParamSets {
    pub vps: Option<(usize, usize)>,
    pub sps: Option<(usize, usize)>,
    pub pps: Option<(usize, usize)>,
}

/// Iterates NAL units in an Annex-B buffer as `(start, end)` ranges
/// (without start codes or trailing zero bytes).
pub fn nal_units(buf: &[u8]) -> impl Iterator<Item = (usize, usize)> + '_ {
    let mut pos = find_start(buf, 0);
    core::iter::from_fn(move || {
        let (_, payload) = pos?;
        let next = find_start(buf, payload);
        let mut end = next.map_or(buf.len(), |(code, _)| code);
        while end > payload && buf[end - 1] == 0 {
            end -= 1;
        }
        pos = next;
        Some((payload, end))
    })
}

/// Finds the next `00 00 01` at or after `from`. Returns (start code
/// position, first payload byte).
fn find_start(buf: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while i + 3 <= buf.len() {
        if buf[i + 2] > 1 {
            i += 3;
        } else if buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 1 {
            return Some((i, i + 3));
        } else {
            i += 1;
        }
    }
    None
}

#[inline]
pub fn nal_type(first_byte: u8) -> u8 {
    (first_byte >> 1) & 0x3f
}

/// Rewrites `au` into `out` as length-prefixed NALs, leaving out parameter
/// sets, AUDs and SEI (VideoToolbox needs none of them in the sample).
/// Returns where the parameter sets are in `au`.
pub fn to_length_prefixed(au: &[u8], out: &mut Vec<u8>) -> ParamSets {
    out.clear();
    let mut ps = ParamSets::default();
    for (s, e) in nal_units(au) {
        if e <= s {
            continue;
        }
        match nal_type(au[s]) {
            NAL_VPS => ps.vps = Some((s, e)),
            NAL_SPS => ps.sps = Some((s, e)),
            NAL_PPS => ps.pps = Some((s, e)),
            NAL_AUD | NAL_SEI_PREFIX | NAL_SEI_SUFFIX => {}
            _ => {
                out.extend_from_slice(&((e - s) as u32).to_be_bytes());
                out.extend_from_slice(&au[s..e]);
            }
        }
    }
    ps
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nal(ty: u8, body: &[u8]) -> Vec<u8> {
        let mut v = vec![ty << 1, 1];
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn splits_params_and_prefixes_lengths() {
        let vps = nal(NAL_VPS, &[1, 2]);
        let sps = nal(NAL_SPS, &[3, 4, 0, 0, 3, 1]); // emulation prevention kept
        let pps = nal(NAL_PPS, &[5]);
        let idr = nal(19, &[9, 9, 9]);
        let idr2 = nal(19, &[8, 8]);
        let mut au = Vec::new();
        for (code, n) in [
            (&[0, 0, 0, 1][..], &vps),
            (&[0, 0, 1][..], &sps),
            (&[0, 0, 0, 1][..], &pps),
            (&[0, 0, 1][..], &idr),
            (&[0, 0, 0, 1][..], &idr2),
        ] {
            au.extend_from_slice(code);
            au.extend_from_slice(n);
        }
        let mut out = Vec::new();
        let ps = to_length_prefixed(&au, &mut out);
        let get = |r: Option<(usize, usize)>| r.map(|(s, e)| au[s..e].to_vec());
        assert_eq!(get(ps.vps), Some(vps));
        assert_eq!(get(ps.sps), Some(sps));
        assert_eq!(get(ps.pps), Some(pps));
        let mut expect = Vec::new();
        for n in [&idr, &idr2] {
            expect.extend_from_slice(&(n.len() as u32).to_be_bytes());
            expect.extend_from_slice(n);
        }
        assert_eq!(out, expect);
    }

    #[test]
    fn p_frame_without_params() {
        let p = nal(1, &[7; 40]);
        let mut au = vec![0, 0, 0, 1];
        au.extend_from_slice(&p);
        let mut out = Vec::new();
        let ps = to_length_prefixed(&au, &mut out);
        assert_eq!(ps, ParamSets::default());
        assert_eq!(&out[..4], &(p.len() as u32).to_be_bytes());
        assert_eq!(&out[4..], &p[..]);
    }
}
