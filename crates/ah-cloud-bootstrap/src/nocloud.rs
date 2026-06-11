// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal NoCloud seed.iso writer.
//!
//! cloud-init's NoCloud datasource expects a CD-ROM whose volume label
//! is `cidata` (or `CIDATA`) and which contains two files at the root:
//! `meta-data` and `user-data`. (An optional `network-config` is also
//! supported but we don't need it.)
//!
//! The full ISO9660 spec is huge, but the slice cloud-init actually
//! reads is tiny: a Primary Volume Descriptor naming the volume, a Path
//! Table that names the root directory, and a root-directory record
//! holding two file extents. We hand-craft those structures here rather
//! than bring in a full ISO9660 dependency — the resulting image is
//! ≤ 4 KiB for typical bootstrap payloads and cloud-init parses it
//! without complaint.
//!
//! The writer is deliberately tolerant about file sizes; the practical
//! cap (the platform's adapter-protocol `bootstrap_max_user_data_bytes`)
//! is enforced upstream.

use std::io::Write;

const SECTOR_SIZE: usize = 2048;

/// Build a NoCloud ISO9660 image containing `meta-data` and `user-data`
/// files at the root, with volume label `cidata`.
pub fn build_iso(meta_data: &[u8], user_data: &[u8]) -> Vec<u8> {
    // Layout:
    //   sectors 0..15 — system area (zero-padded)
    //   sector 16     — Primary Volume Descriptor
    //   sector 17     — Volume Descriptor Set Terminator
    //   sector 18     — L-type Path Table (single entry: root)
    //   sector 19     — M-type Path Table (single entry: root)
    //   sector 20     — Root directory extent (self + parent + 2 files)
    //   sector 21..   — file extents (meta-data, then user-data)

    let root_extent_lba = 20u32;
    let meta_extent_lba = 21u32;
    let meta_sectors = sectors_for(meta_data.len());
    let user_extent_lba = meta_extent_lba + meta_sectors as u32;
    let user_sectors = sectors_for(user_data.len());
    let total_sectors = user_extent_lba + user_sectors as u32;

    let mut iso = vec![0u8; total_sectors as usize * SECTOR_SIZE];

    // -----------------------------------------------------------------------
    // Sector 16 — Primary Volume Descriptor
    // -----------------------------------------------------------------------
    {
        let off = 16 * SECTOR_SIZE;
        let mut w = &mut iso[off..off + SECTOR_SIZE];
        // type=1 (Primary), id="CD001", version=1, unused=0
        w.write_all(&[1]).unwrap();
        w.write_all(b"CD001").unwrap();
        w.write_all(&[1, 0]).unwrap();
        // system identifier (32 bytes, A-characters, space-padded)
        write_a_str(&mut w, "", 32);
        // volume identifier (32 bytes) — cloud-init keys on this being "cidata".
        write_d_str(&mut w, "cidata", 32);
        // unused (8 bytes)
        w.write_all(&[0u8; 8]).unwrap();
        // volume space size (both byte orders)
        write_lsb_msb_32(&mut w, total_sectors);
        // unused (32 bytes)
        w.write_all(&[0u8; 32]).unwrap();
        // volume set size (both): 1
        write_lsb_msb_16(&mut w, 1);
        // volume sequence number (both): 1
        write_lsb_msb_16(&mut w, 1);
        // logical block size (both): 2048
        write_lsb_msb_16(&mut w, SECTOR_SIZE as u16);
        // path table size (both): 10 bytes (single L-table entry).
        write_lsb_msb_32(&mut w, 10);
        // location of L path table
        write_u32_le(&mut w, 18);
        // location of optional L path table
        write_u32_le(&mut w, 0);
        // location of M path table
        write_u32_be(&mut w, 19);
        // location of optional M path table
        write_u32_be(&mut w, 0);
        // root directory record (34 bytes)
        write_root_dir_record(&mut w, root_extent_lba, root_dir_size());
        // volume set identifier (128) / publisher (128) / data preparer (128) /
        // application identifier (128) — all space-padded.
        for _ in 0..4 {
            write_a_str(&mut w, "", 128);
        }
        // copyright file id (38) / abstract file id (36) / bibliographic file id (37)
        write_d_str(&mut w, "", 37);
        write_d_str(&mut w, "", 37);
        write_d_str(&mut w, "", 37);
        // volume creation date/time (17 bytes) — all zeros (cloud-init ignores).
        // modification, expiration, effective dates (17 each).
        for _ in 0..4 {
            w.write_all(&[b'0'; 16]).unwrap();
            w.write_all(&[0u8; 1]).unwrap();
        }
        // file structure version
        w.write_all(&[1]).unwrap();
        // remaining bytes already zero from the initial fill.
    }

    // -----------------------------------------------------------------------
    // Sector 17 — Volume Descriptor Set Terminator
    // -----------------------------------------------------------------------
    {
        let off = 17 * SECTOR_SIZE;
        iso[off] = 0xff;
        iso[off + 1..off + 6].copy_from_slice(b"CD001");
        iso[off + 6] = 1;
    }

    // -----------------------------------------------------------------------
    // Sector 18 — L-type Path Table (single entry: root)
    // -----------------------------------------------------------------------
    {
        let off = 18 * SECTOR_SIZE;
        // length of directory id (1), ext attr length (1), location (4 LSB),
        // parent dir number (2 LSB), directory id (1 byte: 0x00 = root)
        iso[off] = 1;
        iso[off + 1] = 0;
        iso[off + 2..off + 6].copy_from_slice(&root_extent_lba.to_le_bytes());
        iso[off + 6..off + 8].copy_from_slice(&1u16.to_le_bytes());
        iso[off + 8] = 0;
        // pad to even byte (already even).
    }

    // -----------------------------------------------------------------------
    // Sector 19 — M-type Path Table (single entry: root)
    // -----------------------------------------------------------------------
    {
        let off = 19 * SECTOR_SIZE;
        iso[off] = 1;
        iso[off + 1] = 0;
        iso[off + 2..off + 6].copy_from_slice(&root_extent_lba.to_be_bytes());
        iso[off + 6..off + 8].copy_from_slice(&1u16.to_be_bytes());
        iso[off + 8] = 0;
    }

    // -----------------------------------------------------------------------
    // Sector 20 — Root directory extent (self + parent + meta-data + user-data)
    // -----------------------------------------------------------------------
    {
        let off = root_extent_lba as usize * SECTOR_SIZE;
        let mut cursor = off;
        // self ("\x00") record
        cursor += write_dir_record(
            &mut iso[cursor..],
            0x00,
            root_extent_lba,
            root_dir_size(),
            true,
        );
        // parent ("\x01") record
        cursor += write_dir_record(
            &mut iso[cursor..],
            0x01,
            root_extent_lba,
            root_dir_size(),
            true,
        );
        // "META-DATA;1" record
        cursor += write_named_record(
            &mut iso[cursor..],
            "META-DATA;1",
            meta_extent_lba,
            meta_data.len() as u32,
            false,
        );
        // "USER-DATA;1" record
        let _ = write_named_record(
            &mut iso[cursor..],
            "USER-DATA;1",
            user_extent_lba,
            user_data.len() as u32,
            false,
        );
    }

    // -----------------------------------------------------------------------
    // File extents
    // -----------------------------------------------------------------------
    {
        let off = meta_extent_lba as usize * SECTOR_SIZE;
        iso[off..off + meta_data.len()].copy_from_slice(meta_data);
    }
    {
        let off = user_extent_lba as usize * SECTOR_SIZE;
        iso[off..off + user_data.len()].copy_from_slice(user_data);
    }

    iso
}

/// Parse a NoCloud ISO9660 image and recover (`meta-data`, `user-data`)
/// payloads. The parser is hand-coded to mirror exactly the bytes
/// [`build_iso`] emits — it is not a general-purpose ISO9660 reader,
/// but it is sufficient for round-trip verification in tests.
pub fn parse_iso(iso: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    if iso.len() < 21 * SECTOR_SIZE {
        return None;
    }
    // Verify Primary Volume Descriptor marker.
    let pvd = &iso[16 * SECTOR_SIZE..17 * SECTOR_SIZE];
    if pvd[0] != 1 || &pvd[1..6] != b"CD001" {
        return None;
    }
    // Verify volume identifier is "CIDATA" (D-strings are uppercase).
    let vol = &pvd[40..72];
    let vol_trimmed: &[u8] = vol.split(|&b| b == b' ').next().unwrap_or(b"");
    if vol_trimmed != b"CIDATA" {
        return None;
    }
    // Walk the root directory extent looking for our two named records.
    let root_lba = 20u32;
    let root_off = root_lba as usize * SECTOR_SIZE;
    let mut meta: Option<Vec<u8>> = None;
    let mut user: Option<Vec<u8>> = None;
    let mut cursor = root_off;
    while cursor < root_off + SECTOR_SIZE {
        let len = iso[cursor] as usize;
        if len == 0 {
            break;
        }
        let extent_lba = u32::from_le_bytes(iso[cursor + 2..cursor + 6].try_into().ok()?);
        let data_len = u32::from_le_bytes(iso[cursor + 10..cursor + 14].try_into().ok()?);
        let name_len = iso[cursor + 32] as usize;
        let name = &iso[cursor + 33..cursor + 33 + name_len];
        if name == b"META-DATA;1" {
            let off = extent_lba as usize * SECTOR_SIZE;
            meta = Some(iso[off..off + data_len as usize].to_vec());
        } else if name == b"USER-DATA;1" {
            let off = extent_lba as usize * SECTOR_SIZE;
            user = Some(iso[off..off + data_len as usize].to_vec());
        }
        cursor += len;
    }
    match (meta, user) {
        (Some(m), Some(u)) => Some((m, u)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn sectors_for(byte_len: usize) -> usize {
    if byte_len == 0 {
        1
    } else {
        (byte_len + SECTOR_SIZE - 1) / SECTOR_SIZE
    }
}

fn root_dir_size() -> u32 {
    // Two implicit records (34 + 34) + two named records, each 33 + name
    // padded to even. Name length 11 bytes → record length 44 bytes.
    (34 + 34 + 44 + 44) as u32
}

fn write_lsb_msb_16(w: &mut &mut [u8], v: u16) {
    let mut tmp = [0u8; 4];
    tmp[0..2].copy_from_slice(&v.to_le_bytes());
    tmp[2..4].copy_from_slice(&v.to_be_bytes());
    w.write_all(&tmp).unwrap();
}

fn write_lsb_msb_32(w: &mut &mut [u8], v: u32) {
    let mut tmp = [0u8; 8];
    tmp[0..4].copy_from_slice(&v.to_le_bytes());
    tmp[4..8].copy_from_slice(&v.to_be_bytes());
    w.write_all(&tmp).unwrap();
}

fn write_u32_le(w: &mut &mut [u8], v: u32) {
    w.write_all(&v.to_le_bytes()).unwrap();
}

fn write_u32_be(w: &mut &mut [u8], v: u32) {
    w.write_all(&v.to_be_bytes()).unwrap();
}

/// Write an A-characters string of exactly `len` bytes, space-padded.
fn write_a_str(w: &mut &mut [u8], s: &str, len: usize) {
    let bytes = s.as_bytes();
    let n = bytes.len().min(len);
    w.write_all(&bytes[..n]).unwrap();
    for _ in n..len {
        w.write_all(b" ").unwrap();
    }
}

/// Write a D-characters (ASCII subset) string of exactly `len` bytes,
/// space-padded, uppercased.
fn write_d_str(w: &mut &mut [u8], s: &str, len: usize) {
    let upper = s.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    let n = bytes.len().min(len);
    w.write_all(&bytes[..n]).unwrap();
    for _ in n..len {
        w.write_all(b" ").unwrap();
    }
}

/// Write the root-directory record embedded inside the PVD (34 bytes).
fn write_root_dir_record(w: &mut &mut [u8], extent_lba: u32, data_len: u32) {
    let mut buf = [0u8; 34];
    let mut p = 0;
    buf[p] = 34;
    p += 1; // length
    buf[p] = 0;
    p += 1; // ext attr length
    buf[p..p + 4].copy_from_slice(&extent_lba.to_le_bytes());
    p += 4;
    buf[p..p + 4].copy_from_slice(&extent_lba.to_be_bytes());
    p += 4;
    buf[p..p + 4].copy_from_slice(&data_len.to_le_bytes());
    p += 4;
    buf[p..p + 4].copy_from_slice(&data_len.to_be_bytes());
    p += 4;
    // recording date/time (7 bytes) — zero (ignored).
    p += 7;
    buf[p] = 0x02;
    p += 1; // file flags (directory)
    buf[p] = 0;
    p += 1; // file unit size
    buf[p] = 0;
    p += 1; // interleave gap
    buf[p..p + 2].copy_from_slice(&1u16.to_le_bytes());
    p += 2;
    buf[p..p + 2].copy_from_slice(&1u16.to_be_bytes());
    p += 2;
    buf[p] = 1;
    p += 1; // name length
    buf[p] = 0x00; // name (root = single null byte)
    let _ = p; // silence unused
    w.write_all(&buf).unwrap();
}

/// Write a directory entry for `self` or `parent` (name byte is
/// `0x00` or `0x01`).
fn write_dir_record(
    out: &mut [u8],
    name_byte: u8,
    extent_lba: u32,
    data_len: u32,
    is_dir: bool,
) -> usize {
    out[0] = 34;
    out[1] = 0;
    out[2..6].copy_from_slice(&extent_lba.to_le_bytes());
    out[6..10].copy_from_slice(&extent_lba.to_be_bytes());
    out[10..14].copy_from_slice(&data_len.to_le_bytes());
    out[14..18].copy_from_slice(&data_len.to_be_bytes());
    // 7 bytes recording date/time (offsets 18..25) — zeroed.
    out[25] = if is_dir { 0x02 } else { 0x00 };
    out[26] = 0;
    out[27] = 0;
    out[28..30].copy_from_slice(&1u16.to_le_bytes());
    out[30..32].copy_from_slice(&1u16.to_be_bytes());
    out[32] = 1; // name length
    out[33] = name_byte;
    34
}

/// Write a file directory entry for an 11-char name like `META-DATA;1`.
fn write_named_record(
    out: &mut [u8],
    name: &str,
    extent_lba: u32,
    data_len: u32,
    is_dir: bool,
) -> usize {
    let name_bytes = name.as_bytes();
    // Record length = 33 + name_len, padded to even.
    let mut rec_len = 33 + name_bytes.len();
    if rec_len % 2 != 0 {
        rec_len += 1;
    }
    out[0] = rec_len as u8;
    out[1] = 0;
    out[2..6].copy_from_slice(&extent_lba.to_le_bytes());
    out[6..10].copy_from_slice(&extent_lba.to_be_bytes());
    out[10..14].copy_from_slice(&data_len.to_le_bytes());
    out[14..18].copy_from_slice(&data_len.to_be_bytes());
    out[25] = if is_dir { 0x02 } else { 0x00 };
    out[26] = 0;
    out[27] = 0;
    out[28..30].copy_from_slice(&1u16.to_le_bytes());
    out[30..32].copy_from_slice(&1u16.to_be_bytes());
    out[32] = name_bytes.len() as u8;
    out[33..33 + name_bytes.len()].copy_from_slice(name_bytes);
    rec_len
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_then_parse_roundtrips() {
        let meta = b"instance-id: ah-vm-1\nlocal-hostname: ah\n";
        let user = b"#cloud-config\nbootcmd:\n  - echo hi\n";
        let iso = build_iso(meta, user);
        assert!(iso.len() >= 21 * SECTOR_SIZE);
        // PVD marker present.
        assert_eq!(iso[16 * SECTOR_SIZE], 1);
        assert_eq!(&iso[16 * SECTOR_SIZE + 1..16 * SECTOR_SIZE + 6], b"CD001");

        let (m, u) = parse_iso(&iso).expect("parse");
        assert_eq!(m, meta);
        assert_eq!(u, user);
    }

    #[test]
    fn parse_rejects_garbage() {
        assert!(parse_iso(&[0u8; 100]).is_none());
        assert!(parse_iso(&[0u8; 21 * SECTOR_SIZE]).is_none());
    }

    #[test]
    fn parse_rejects_wrong_volume_label() {
        let mut iso = build_iso(b"meta", b"user");
        // Overwrite the volume identifier with something else.
        iso[16 * SECTOR_SIZE + 40] = b'X';
        assert!(parse_iso(&iso).is_none());
    }
}
