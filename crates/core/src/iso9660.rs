//! Minimal ISO 9660 + Joliet writer for single-file images (the Windows answer-file disc)
//! and a reader for the primary volume label (used to detect a Windows ISO's language).
//!
//! Built in Rust so VKing never shells out to `xorriso`/`genisoimage` at runtime.

use std::io::{Read, Seek};

/// Logical sector / block size used by every ISO 9660 image.
pub const SECTOR: usize = 2048;

const LBA_PVD: usize = 16;
const LBA_JOLIET_SVD: usize = 17;
const LBA_TERMINATOR: usize = 18;
const LBA_ISO_PATH_L: usize = 19;
const LBA_ISO_PATH_M: usize = 20;
const LBA_JOLIET_PATH_L: usize = 21;
const LBA_JOLIET_PATH_M: usize = 22;
const LBA_ISO_ROOT: usize = 23;
const LBA_JOLIET_ROOT: usize = 24;
const LBA_FILE: usize = 25;
/// One root entry: 8-byte header + 1-byte identifier + 1 pad byte.
const PATH_TABLE_SIZE: u32 = 10;
const STANDARD_ID: &[u8; 5] = b"CD001";

/// Build an ISO 9660 image containing exactly one file in its root directory, readable both
/// through the primary ISO 9660 tree (`FILE.EXT;1`, uppercase) and the Joliet tree (name as given).
pub fn build_single_file_iso(volume_id: &str, file_name: &str, data: &[u8]) -> Vec<u8> {
    let file_sectors = data.len().div_ceil(SECTOR);
    let total_sectors = LBA_FILE + file_sectors;
    let mut iso = vec![0u8; total_sectors * SECTOR];

    let iso_vol_id = iso_d_chars(volume_id, 32);
    let joliet_vol_id: String = volume_id.chars().take(16).collect();
    write_sector(
        &mut iso,
        LBA_PVD,
        &volume_descriptor(VolumeKind::Primary, &iso_vol_id, total_sectors),
    );
    write_sector(
        &mut iso,
        LBA_JOLIET_SVD,
        &volume_descriptor(VolumeKind::Joliet, &joliet_vol_id, total_sectors),
    );
    let mut terminator = [0u8; SECTOR];
    terminator[0] = 255;
    terminator[1..6].copy_from_slice(STANDARD_ID);
    terminator[6] = 1;
    write_sector(&mut iso, LBA_TERMINATOR, &terminator);

    write_sector(&mut iso, LBA_ISO_PATH_L, &path_table(LBA_ISO_ROOT, false));
    write_sector(&mut iso, LBA_ISO_PATH_M, &path_table(LBA_ISO_ROOT, true));
    write_sector(
        &mut iso,
        LBA_JOLIET_PATH_L,
        &path_table(LBA_JOLIET_ROOT, false),
    );
    write_sector(
        &mut iso,
        LBA_JOLIET_PATH_M,
        &path_table(LBA_JOLIET_ROOT, true),
    );

    let iso_name = format!("{};1", iso_file_name(file_name));
    let joliet_name: Vec<u8> = file_name
        .encode_utf16()
        .take(64)
        .flat_map(u16::to_be_bytes)
        .collect();
    write_sector(
        &mut iso,
        LBA_ISO_ROOT,
        &root_directory(LBA_ISO_ROOT, iso_name.as_bytes(), data.len()),
    );
    write_sector(
        &mut iso,
        LBA_JOLIET_ROOT,
        &root_directory(LBA_JOLIET_ROOT, &joliet_name, data.len()),
    );

    iso[LBA_FILE * SECTOR..LBA_FILE * SECTOR + data.len()].copy_from_slice(data);
    iso
}

/// Read the primary volume descriptor's volume identifier (trailing spaces trimmed).
pub fn read_volume_id<R: Read + Seek>(reader: &mut R) -> std::io::Result<String> {
    let invalid = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "not an ISO 9660 image (no primary volume descriptor)",
        )
    };
    reader.seek(std::io::SeekFrom::Start((LBA_PVD * SECTOR) as u64))?;
    let mut pvd = [0u8; SECTOR];
    reader.read_exact(&mut pvd).map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            invalid()
        } else {
            e
        }
    })?;
    if pvd[0] != 1 || &pvd[1..6] != STANDARD_ID {
        return Err(invalid());
    }
    Ok(String::from_utf8_lossy(&pvd[40..72])
        .trim_end_matches([' ', '\0'])
        .to_string())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VolumeKind {
    Primary,
    Joliet,
}

fn write_sector(iso: &mut [u8], lba: usize, sector: &[u8]) {
    iso[lba * SECTOR..lba * SECTOR + sector.len()].copy_from_slice(sector);
}

fn both_endian_32(v: u32) -> [u8; 8] {
    let mut out = [0u8; 8];
    out[..4].copy_from_slice(&v.to_le_bytes());
    out[4..].copy_from_slice(&v.to_be_bytes());
    out
}

fn both_endian_16(v: u16) -> [u8; 4] {
    let mut out = [0u8; 4];
    out[..2].copy_from_slice(&v.to_le_bytes());
    out[2..].copy_from_slice(&v.to_be_bytes());
    out
}

/// Uppercase ISO 9660 d-characters (A–Z, 0–9, `_`), truncated to `max` bytes.
fn iso_d_chars(s: &str, max: usize) -> String {
    s.chars()
        .map(|c| match c.to_ascii_uppercase() {
            u @ ('A'..='Z' | '0'..='9' | '_') => u,
            _ => '_',
        })
        .take(max)
        .collect()
}

/// Uppercase file name of d-characters plus a single `.` separator, at most 30 bytes.
fn iso_file_name(name: &str) -> String {
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    let ext = iso_d_chars(ext, 8);
    let stem = iso_d_chars(stem, 30 - 1 - ext.len());
    format!("{stem}.{ext}")
}

/// Fill a text field with space padding: ASCII for the primary tree, UCS-2BE for Joliet.
fn put_text(field: &mut [u8], text: &str, kind: VolumeKind) {
    match kind {
        VolumeKind::Primary => {
            field.fill(b' ');
            let bytes = text.as_bytes();
            let n = bytes.len().min(field.len());
            field[..n].copy_from_slice(&bytes[..n]);
        }
        VolumeKind::Joliet => {
            for pair in field.as_chunks_mut::<2>().0 {
                *pair = [0x00, 0x20];
            }
            for (i, unit) in text.encode_utf16().take(field.len() / 2).enumerate() {
                field[i * 2..i * 2 + 2].copy_from_slice(&unit.to_be_bytes());
            }
        }
    }
}

fn volume_descriptor(kind: VolumeKind, volume_id: &str, total_sectors: usize) -> [u8; SECTOR] {
    let mut vd = [0u8; SECTOR];
    vd[0] = if kind == VolumeKind::Primary { 1 } else { 2 };
    vd[1..6].copy_from_slice(STANDARD_ID);
    vd[6] = 1;
    put_text(&mut vd[8..40], "", kind); // system identifier
    put_text(&mut vd[40..72], volume_id, kind);
    vd[80..88].copy_from_slice(&both_endian_32(total_sectors as u32));
    if kind == VolumeKind::Joliet {
        vd[88..91].copy_from_slice(b"%/E"); // UCS-2 level 3
    }
    vd[120..124].copy_from_slice(&both_endian_16(1)); // volume set size
    vd[124..128].copy_from_slice(&both_endian_16(1)); // volume sequence number
    vd[128..132].copy_from_slice(&both_endian_16(SECTOR as u16));
    vd[132..140].copy_from_slice(&both_endian_32(PATH_TABLE_SIZE));
    let (path_l, path_m, root) = match kind {
        VolumeKind::Primary => (LBA_ISO_PATH_L, LBA_ISO_PATH_M, LBA_ISO_ROOT),
        VolumeKind::Joliet => (LBA_JOLIET_PATH_L, LBA_JOLIET_PATH_M, LBA_JOLIET_ROOT),
    };
    vd[140..144].copy_from_slice(&(path_l as u32).to_le_bytes());
    vd[148..152].copy_from_slice(&(path_m as u32).to_be_bytes());
    vd[156..190].copy_from_slice(&dir_record(root, SECTOR, true, &[0]));
    for range in [190..318, 318..446, 446..574, 574..702] {
        put_text(&mut vd[range], "", kind); // volume set, publisher, preparer, application
    }
    for range in [702..739, 739..776, 776..813] {
        put_text(&mut vd[range], "", kind); // copyright, abstract, bibliographic file ids
    }
    for start in [813, 830, 847, 864] {
        // "Unset" date: 16 ASCII zeros + GMT offset 0.
        vd[start..start + 16].fill(b'0');
        vd[start + 16] = 0;
    }
    vd[881] = 1; // file structure version
    vd
}

fn dir_record(extent_lba: usize, data_len: usize, is_dir: bool, name: &[u8]) -> Vec<u8> {
    let len = (33 + name.len()).next_multiple_of(2);
    let mut rec = vec![0u8; len];
    rec[0] = len as u8;
    rec[2..10].copy_from_slice(&both_endian_32(extent_lba as u32));
    rec[10..18].copy_from_slice(&both_endian_32(data_len as u32));
    // rec[18..25]: recording date left zeroed ("not specified").
    rec[25] = if is_dir { 0x02 } else { 0x00 };
    rec[28..32].copy_from_slice(&both_endian_16(1));
    rec[32] = name.len() as u8;
    rec[33..33 + name.len()].copy_from_slice(name);
    rec
}

fn root_directory(self_lba: usize, file_name: &[u8], file_len: usize) -> Vec<u8> {
    let mut dir = Vec::with_capacity(SECTOR);
    dir.extend(dir_record(self_lba, SECTOR, true, &[0])); // "."
    dir.extend(dir_record(self_lba, SECTOR, true, &[1])); // ".." (root is its own parent)
    dir.extend(dir_record(LBA_FILE, file_len, false, file_name));
    dir
}

fn path_table(root_lba: usize, big_endian: bool) -> Vec<u8> {
    let mut pt = vec![0u8; PATH_TABLE_SIZE as usize];
    pt[0] = 1; // identifier length
    let lba = root_lba as u32;
    pt[2..6].copy_from_slice(&if big_endian {
        lba.to_be_bytes()
    } else {
        lba.to_le_bytes()
    });
    pt[6..8].copy_from_slice(&if big_endian {
        1u16.to_be_bytes()
    } else {
        1u16.to_le_bytes()
    });
    // pt[8] = 0x00 (root identifier), pt[9] = pad.
    pt
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn le32(b: &[u8]) -> usize {
        u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize
    }

    /// Follow the PVD (LBA 16) or Joliet SVD (LBA 17) root record and return the first file.
    fn find_root_file(iso: &[u8], joliet: bool) -> Option<(String, Vec<u8>)> {
        let vd = &iso[(if joliet { 17 } else { 16 }) * SECTOR..][..SECTOR];
        let root = &vd[156..156 + 34];
        let dir_lba = le32(&root[2..6]);
        let dir_len = le32(&root[10..14]);
        let dir = &iso[dir_lba * SECTOR..dir_lba * SECTOR + dir_len];
        let mut off = 0;
        while off < dir.len() {
            let len = dir[off] as usize;
            if len == 0 {
                break;
            }
            let rec = &dir[off..off + len];
            let name_len = rec[32] as usize;
            let name = &rec[33..33 + name_len];
            let is_dir = rec[25] & 0x02 != 0;
            if !is_dir && !(name_len == 1 && (name[0] == 0 || name[0] == 1)) {
                let name = if joliet {
                    let units: Vec<u16> = name
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| u16::from_be_bytes(*c))
                        .collect();
                    String::from_utf16(&units).ok()?
                } else {
                    String::from_utf8(name.to_vec()).ok()?
                };
                let lba = le32(&rec[2..6]);
                let size = le32(&rec[10..14]);
                return Some((name, iso[lba * SECTOR..lba * SECTOR + size].to_vec()));
            }
            off += len;
        }
        None
    }

    #[test]
    fn iso_round_trips_file_in_both_trees() {
        let iso = build_single_file_iso("AUTOUNATTEND", "autounattend.xml", b"<x/>");
        assert_eq!(iso.len() % SECTOR, 0);
        assert_eq!(iso.len(), 26 * SECTOR);
        assert_eq!(
            find_root_file(&iso, false),
            Some(("AUTOUNATTEND.XML;1".to_string(), b"<x/>".to_vec()))
        );
        assert_eq!(
            find_root_file(&iso, true),
            Some(("autounattend.xml".to_string(), b"<x/>".to_vec()))
        );
    }

    #[test]
    fn multi_sector_file_is_contiguous() {
        let payload: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        let iso = build_single_file_iso("AUTOUNATTEND", "autounattend.xml", &payload);
        assert_eq!(iso.len(), 28 * SECTOR);
        assert_eq!(find_root_file(&iso, false).unwrap().1, payload);
        assert_eq!(find_root_file(&iso, true).unwrap().1, payload);
    }

    #[test]
    fn read_volume_id_trims_padding() {
        let iso = build_single_file_iso("AUTOUNATTEND", "autounattend.xml", b"<x/>");
        assert_eq!(
            read_volume_id(&mut Cursor::new(&iso)).unwrap(),
            "AUTOUNATTEND"
        );

        let mut fake = vec![0u8; 18 * SECTOR];
        let pvd = &mut fake[16 * SECTOR..17 * SECTOR];
        pvd[..7].copy_from_slice(&[1, b'C', b'D', b'0', b'0', b'1', 1]);
        let mut label = *b"                                ";
        label[..23].copy_from_slice(b"CCCOMA_X64FRE_DE-DE_DV9");
        pvd[40..72].copy_from_slice(&label);
        assert_eq!(
            read_volume_id(&mut Cursor::new(&fake)).unwrap(),
            "CCCOMA_X64FRE_DE-DE_DV9"
        );
    }

    #[test]
    fn rejects_non_iso() {
        let zeros = vec![0u8; 40 * 1024];
        let err = read_volume_id(&mut Cursor::new(&zeros)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    /// Manual cross-check helper: `VKING_ISO_OUT=/path/t.iso cargo test -p vmui-core
    /// dump_sample_iso -- --ignored`, then inspect the file with `xorriso`.
    #[test]
    #[ignore]
    fn dump_sample_iso() {
        let out = std::env::var("VKING_ISO_OUT").expect("set VKING_ISO_OUT");
        let payload = b"<?xml version=\"1.0\"?><unattend/>\n";
        std::fs::write(
            out,
            build_single_file_iso("AUTOUNATTEND", "autounattend.xml", payload),
        )
        .unwrap();
    }
}
