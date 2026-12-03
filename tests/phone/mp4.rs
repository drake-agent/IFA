//! Just enough of an MP4 reader to tell a recording is a playable video
//! file: the box tree, the tracks, the clock and the sample table.

/// What a recording's file says about itself.
#[derive(Debug, Default)]
pub struct Facts {
    /// `ftyp` major brand.
    pub brand: String,
    /// Handler types of the tracks (`vide`, `soun`, …).
    pub tracks: Vec<String>,
    /// Sample entry of the video track (`hvc1`, `hev1`, …).
    pub codec: String,
    /// `mdhd` timescale and duration of the video track.
    pub timescale: u32,
    pub duration: u64,
    /// Samples in `stsz`, and in `stss` (None: no `stss`, every sample is sync).
    pub samples: u32,
    pub sync_samples: Option<u32>,
    /// Bytes of `mdat` payload, and the largest chunk offset.
    pub mdat_bytes: u64,
    pub last_chunk_offset: u64,
}

const CONTAINERS: &[&[u8; 4]] = &[b"moov", b"trak", b"mdia", b"minf", b"stbl"];

/// Read the facts, or say what is wrong with the file.
pub fn facts(bytes: &[u8]) -> Result<Facts, String> {
    let mut f = Facts::default();
    walk(bytes, &mut f, 0)?;
    if f.brand.is_empty() {
        return Err("no ftyp box".into());
    }
    if f.tracks.is_empty() {
        return Err("no moov/trak".into());
    }
    if f.mdat_bytes == 0 {
        return Err("no media data (mdat empty or missing)".into());
    }
    if f.last_chunk_offset >= bytes.len() as u64 {
        return Err(format!(
            "a chunk offset {} is past the end of the file ({} bytes)",
            f.last_chunk_offset,
            bytes.len()
        ));
    }
    Ok(f)
}

fn u32_at(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]])).ok_or_else(|| "box cut short".into())
}

fn u64_at(b: &[u8], at: usize) -> Result<u64, String> {
    Ok((u64::from(u32_at(b, at)?) << 32) | u64::from(u32_at(b, at + 4)?))
}

fn walk(b: &[u8], f: &mut Facts, depth: usize) -> Result<(), String> {
    let mut at = 0usize;
    while at + 8 <= b.len() {
        let size32 = u32_at(b, at)? as u64;
        let kind: [u8; 4] = b[at + 4..at + 8].try_into().expect("4 bytes");
        let (head, size) = match size32 {
            1 => (16, u64_at(b, at + 8)?),
            0 => (8, (b.len() - at) as u64),
            n => (8, n),
        };
        if size < head as u64 || at as u64 + size > b.len() as u64 {
            return Err(format!("box {} at {at} has a bad size {size}", String::from_utf8_lossy(&kind)));
        }
        let body = &b[at + head..at + size as usize];
        leaf(&kind, body, f, depth)?;
        at += size as usize;
    }
    Ok(())
}

fn leaf(kind: &[u8; 4], body: &[u8], f: &mut Facts, depth: usize) -> Result<(), String> {
    if CONTAINERS.contains(&kind) {
        return walk(body, f, depth + 1);
    }
    let video = f.tracks.last().is_some_and(|t| t == "vide");
    match kind {
        b"ftyp" => f.brand = String::from_utf8_lossy(body.get(..4).unwrap_or_default()).into_owned(),
        b"mdat" => f.mdat_bytes += body.len() as u64,
        b"hdlr" => f.tracks.push(String::from_utf8_lossy(body.get(8..12).unwrap_or_default()).into_owned()),
        // mdhd comes before hdlr inside mdia: keep the last one seen and
        // trust it only when hdlr then says video.
        b"mdhd" => {
            let (timescale, duration) = match body.first() {
                Some(1) => (u32_at(body, 20)?, u64_at(body, 24)?),
                _ => (u32_at(body, 12)?, u64::from(u32_at(body, 16)?)),
            };
            f.timescale = timescale;
            f.duration = duration;
        }
        b"stsd" if video => f.codec = String::from_utf8_lossy(body.get(12..16).unwrap_or_default()).into_owned(),
        b"stsz" if video => f.samples = u32_at(body, 8)?,
        b"stss" if video => f.sync_samples = Some(u32_at(body, 4)?),
        b"stco" if video => {
            let n = u32_at(body, 4)? as usize;
            for i in 0..n {
                f.last_chunk_offset = f.last_chunk_offset.max(u64::from(u32_at(body, 8 + 4 * i)?));
            }
        }
        b"co64" if video => {
            let n = u32_at(body, 4)? as usize;
            for i in 0..n {
                f.last_chunk_offset = f.last_chunk_offset.max(u64_at(body, 8 + 8 * i)?);
            }
        }
        _ => {}
    }
    Ok(())
}

/// Width and height from a PNG's IHDR, checking the signature.
pub fn png_size(bytes: &[u8]) -> Result<(u32, u32), String> {
    if bytes.get(..8) != Some(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A][..]) {
        return Err("not a PNG (bad signature)".into());
    }
    if bytes.get(12..16) != Some(&b"IHDR"[..]) {
        return Err("PNG without IHDR first".into());
    }
    Ok((u32_at(bytes, 16)?, u32_at(bytes, 20)?))
}
