//! Inno's loader can declare asInvoker even for administrator-only setups.
//! Read the packed SetupHeader (issrc is-7_0_2) without loading any code.
use lzma_rust2::LzmaReader;
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
};

const LIMIT: usize = 4 * 1024 * 1024;
const INVALID: io::ErrorKind = io::ErrorKind::InvalidData;

/// Only an unknown format version may defer to an independent package source.
/// Missing, malformed and undecodable records always veto installation.
pub(super) fn current_user(file: &mut File) -> Option<bool> {
    inspect(file).unwrap_or(Some(false))
}

fn require(valid: bool) -> io::Result<()> {
    valid.then_some(()).ok_or_else(|| INVALID.into())
}

fn field<const N: usize>(bytes: &[u8], at: usize) -> io::Result<[u8; N]> {
    bytes
        .get(at..)
        .and_then(|b| b.first_chunk())
        .copied()
        .ok_or_else(|| INVALID.into())
}

fn word(bytes: &[u8], at: usize) -> io::Result<usize> {
    Ok(u16::from_le_bytes(field(bytes, at)?) as usize)
}

fn dword(bytes: &[u8], at: usize) -> io::Result<u32> {
    Ok(u32::from_le_bytes(field(bytes, at)?))
}

fn resources(file: &mut File) -> io::Result<(u32, Vec<u8>)> {
    file.rewind()?;
    let mut dos = [0; 64];
    file.read_exact(&mut dos)?;
    require(dos.starts_with(b"MZ"))?;
    let pe = u64::from(dword(&dos, 60)?);
    file.seek(SeekFrom::Start(pe))?;
    let mut header = [0; 160];
    file.read_exact(&mut header)?;
    let count = word(&header, 6)?;
    require(header.starts_with(b"PE\0\0") && (1..=96).contains(&count))?;
    let directories = 24
        + match word(&header, 24)? {
            0x10b => 96,
            0x20b => 112,
            _ => return Err(INVALID.into()),
        };
    let sections = 24 + word(&header, 20)?;
    require(sections >= directories + 24 && dword(&header, directories - 4)? >= 3)?;
    let rva = dword(&header, directories + 16)?;
    let size = dword(&header, directories + 20)?;
    require((64..=LIMIT).contains(&(size as usize)))?;
    file.seek(SeekFrom::Start(pe + sections as u64))?;
    for _ in 0..count {
        let mut section = [0; 40];
        file.read_exact(&mut section)?;
        let Some(delta) = rva.checked_sub(dword(&section, 12)?) else {
            continue;
        };
        if delta >= dword(&section, 8)? {
            continue;
        }
        require(delta.checked_add(size).ok_or(INVALID)? <= dword(&section, 16)?)?;
        let offset = u64::from(dword(&section, 20)?) + u64::from(delta);
        file.seek(SeekFrom::Start(offset))?;
        let mut bytes = vec![0; size as usize];
        file.read_exact(&mut bytes)?;
        return Ok((rva, bytes));
    }
    Err(INVALID.into())
}

fn resource(bytes: &[u8], offset: usize, id: Option<u32>) -> io::Result<usize> {
    let table = bytes.get(offset..).ok_or(INVALID)?;
    let count = word(table, 12)? + word(table, 14)?;
    require(id.is_some() || count == 1)?;
    let mut found = None;
    for entry in table
        .get(16..16 + count * 8)
        .ok_or(INVALID)?
        .as_chunks::<8>()
        .0
    {
        if let Some(id) = id
            && dword(entry, 0)? != id
        {
            continue;
        }
        let target = dword(entry, 4)?;
        require(found.is_none() && (target >> 31 == 1) == id.is_some())?;
        found = Some((target & 0x7fff_ffff) as usize);
    }
    found.ok_or_else(|| INVALID.into())
}

fn payload(bytes: &[u8]) -> io::Result<&[u8]> {
    let body = bytes.get(4..).ok_or(INVALID)?;
    require(!body.is_empty() && crc32fast::hash(body) == dword(bytes, 0)?)?;
    Ok(body)
}

fn inspect(file: &mut File) -> io::Result<Option<bool>> {
    let (rva, bytes) = resources(file)?;
    // RT_RCDATA / SetupLdrOffsetTableResID / exactly one language.
    let data = resource(&bytes, 0, Some(10))?;
    let loader = resource(&bytes, data, Some(11111))?;
    let item = resource(&bytes, loader, None)?;
    let start = dword(&bytes, item)?.checked_sub(rva).ok_or(INVALID)? as usize;
    let size = dword(&bytes, item + 4)? as usize;
    let table = bytes
        .get(start..)
        .and_then(|b| b.get(..size))
        .ok_or(INVALID)?;
    require(table.starts_with(b"rDlPtS"))?;
    if size != 64 || dword(table, 12)? != 2 {
        return Ok(None);
    }
    require(
        table.starts_with(b"rDlPtS\xcd\xe6\xd7\x7b\x0b\x2a")
            && crc32fast::hash(&table[..60]) == dword(table, 60)?,
    )?;
    let total = u64::from_le_bytes(field(table, 16)?);
    let setup = u64::from_le_bytes(field(table, 24)?);
    let metadata = u64::from_le_bytes(field(table, 40)?);
    require(
        total <= file.metadata()?.len()
            && setup < total
            && setup.checked_sub(metadata).ok_or(INVALID)? >= 130,
    )?;
    file.seek(SeekFrom::Start(metadata))?;
    let mut header = [0; 130];
    file.read_exact(&mut header)?;
    let id = &header[..64];
    require(id.starts_with(b"Inno Setup Setup Data ("))?;
    let known = b"Inno Setup Setup Data (7.0.0.3)";
    if !id.starts_with(known) || id[known.len()..].iter().any(|&b| b != 0) {
        return Ok(None);
    }
    // CRC-prefixed encryption record followed by the compressed block header.
    let encryption = payload(&header[64..117])?;
    let block = payload(&header[117..])?;
    let stored = u64::from_le_bytes(field(block, 0)?);
    require(
        encryption[0] == 0
            && block[8] == 1
            && (14..=LIMIT as u64).contains(&stored)
            && stored <= setup - metadata - 130,
    )?;
    let mut compressed = vec![0; stored as usize];
    file.read_exact(&mut compressed)?;
    let mut end = 0;
    for start in (0..compressed.len()).step_by(4100) {
        let next = (start + 4100).min(compressed.len());
        let len = payload(&compressed[start..next])?.len();
        compressed.copy_within(start + 4..next, end);
        end += len;
    }
    // Cap dictionary and output separately, and require a real end marker.
    const DICT: u32 = 2 * 1024 * 1024;
    require(compressed[0] == 0x5d && dword(&compressed, 1)? == DICT)?;
    let reader = LzmaReader::new_with_props(&compressed[5..end], u64::MAX, 0x5d, DICT, None)?;
    let mut decoded = Vec::new();
    reader.take(LIMIT as u64).read_to_end(&mut decoded)?;
    Ok(Some(decoded.len() < LIMIT && user_mode(&decoded)))
}

fn user_mode(mut bytes: &[u8]) -> bool {
    // Skip 39 UTF-16 strings and four byte strings before the fixed fields.
    for i in 0..43 {
        let Ok(n) = dword(bytes, 0) else { return false };
        if i < 39 && !n.is_multiple_of(2) {
            return false;
        }
        let Some(rest) = bytes[4..].get(n as usize..) else {
            return false;
        };
        bytes = rest;
    }
    // prLowest, or prAdmin with explicit /CURRENTUSER override support.
    bytes.len() >= 166 && matches!((bytes[143], bytes[144]), (3, 0 | 1 | 3) | (2, 1 | 3))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_per_user_privileges_or_a_supported_override() {
        let mut header = [0; 43 * 4 + 166];
        for (privilege, flags, expected) in [
            (3, 0, true),
            (2, 0, false),
            (2, 1, true),
            (2, 3, true),
            (2, 2, false),
            (3, 8, false),
            (255, 1, false),
        ] {
            header[43 * 4 + 143] = privilege;
            header[43 * 4 + 144] = flags;
            assert_eq!(user_mode(&header), expected);
        }
        header[43 * 4 + 143] = 3;
        assert!(!user_mode(&header[..header.len() - 1]));
        header[3] = 0x7f;
        assert!(!user_mode(&header));
    }

    #[test]
    #[ignore = "requires locally staged user and machine Inno installers"]
    fn inspect_local_inno_scopes() {
        for (name, expected) in [("RD_TEST_INNO_USER", true), ("RD_TEST_INNO_MACHINE", false)] {
            let mut file = File::open(std::env::var_os(name).unwrap()).unwrap();
            assert_eq!(current_user(&mut file), Some(expected), "{name}");
        }
    }
}
