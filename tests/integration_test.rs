// Integration tests for SigmaOS-debug-symbol-management
#![allow(unused_imports)]

use debug_symbol_management::{
    build_id_path, debuginfod_urls, index_by_build_id, read_build_id, scan_debug_root, BuildId,
    SymbolFile,
};
use std::path::PathBuf;

fn tmp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sigmaos-dbgsyms-{}-{}", tag, std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Build a minimal ELF64 LE with a .note.gnu.build-id section.
fn synthetic_elf_with_build_id(build_id: &[u8]) -> Vec<u8> {
    let note_name = b"GNU\0";
    let note_namesz = note_name.len() as u32;
    let note_descsz = build_id.len() as u32;
    let note_type: u32 = 3; // NT_GNU_BUILD_ID

    let mut note_data = Vec::new();
    note_data.extend_from_slice(&note_namesz.to_le_bytes());
    note_data.extend_from_slice(&note_descsz.to_le_bytes());
    note_data.extend_from_slice(&note_type.to_le_bytes());
    note_data.extend_from_slice(note_name);
    note_data.extend_from_slice(build_id);
    while note_data.len() % 4 != 0 {
        note_data.push(0);
    }

    let shstrtab: &[u8] = b"\0.note.gnu.build-id\0";
    let elf_hdr_size: usize = 64;
    let note_offset = elf_hdr_size;
    let shstrtab_offset = note_offset + note_data.len();
    let shoff_raw = shstrtab_offset + shstrtab.len();
    let shoff_aligned = (shoff_raw + 7) & !7;

    let mut buf = vec![0u8; shoff_aligned + 3 * 64];

    // ELF header
    buf[0..4].copy_from_slice(b"\x7fELF");
    buf[4] = 2; // 64-bit
    buf[5] = 1; // LE
    buf[6] = 1;
    buf[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
    buf[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
    buf[20..24].copy_from_slice(&1u32.to_le_bytes());
    buf[40..48].copy_from_slice(&(shoff_aligned as u64).to_le_bytes());
    buf[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
    buf[58..60].copy_from_slice(&64u16.to_le_bytes()); // e_shentsize
    buf[60..62].copy_from_slice(&3u16.to_le_bytes()); // e_shnum = 3
    buf[62..64].copy_from_slice(&2u16.to_le_bytes()); // e_shstrndx = 2

    buf[note_offset..note_offset + note_data.len()].copy_from_slice(&note_data);
    buf[shstrtab_offset..shstrtab_offset + shstrtab.len()].copy_from_slice(shstrtab);

    // sh[1]: .note.gnu.build-id
    let sh1 = shoff_aligned + 64;
    buf[sh1..sh1 + 4].copy_from_slice(&1u32.to_le_bytes()); // sh_name offset
    buf[sh1 + 4..sh1 + 8].copy_from_slice(&7u32.to_le_bytes()); // SHT_NOTE
    buf[sh1 + 24..sh1 + 32].copy_from_slice(&(note_offset as u64).to_le_bytes());
    buf[sh1 + 32..sh1 + 40].copy_from_slice(&(note_data.len() as u64).to_le_bytes());

    // sh[2]: .shstrtab
    let sh2 = shoff_aligned + 128;
    buf[sh2 + 4..sh2 + 8].copy_from_slice(&3u32.to_le_bytes()); // SHT_STRTAB
    buf[sh2 + 24..sh2 + 32].copy_from_slice(&(shstrtab_offset as u64).to_le_bytes());
    buf[sh2 + 32..sh2 + 40].copy_from_slice(&(shstrtab.len() as u64).to_le_bytes());

    buf
}

// ── read_build_id ──────────────────────────────────────────────────────

#[test]
fn read_build_id_extracts_id_from_synthetic_elf() {
    // Arrange
    let id_bytes: &[u8] = &[
        0xde, 0xad, 0xbe, 0xef, 0xca, 0xfe, 0xba, 0xbe, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07,
        0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16,
        0x17, 0x18,
    ];
    let elf = synthetic_elf_with_build_id(id_bytes);
    let dir = tmp_dir("readid");
    let path = dir.join("test.elf");
    std::fs::write(&path, &elf).unwrap();
    // Act
    let result = read_build_id(&path);
    // Assert
    assert!(
        result.is_some(),
        "should extract build-id from synthetic ELF"
    );
    let bid = result.unwrap();
    assert_eq!(bid.bytes, id_bytes, "extracted bytes must match");
    assert_eq!(bid.hex.len(), id_bytes.len() * 2);
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn read_build_id_returns_none_for_non_elf() {
    // Arrange
    let dir = tmp_dir("notelf");
    let path = dir.join("text.bin");
    std::fs::write(&path, b"not an ELF file\n").unwrap();
    // Act + Assert
    assert!(read_build_id(&path).is_none());
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn read_build_id_returns_none_for_missing_file() {
    // Arrange: path that does not exist
    let path = PathBuf::from("/tmp/sigmaos-dbgsyms-nonexistent.elf");
    // Act + Assert
    assert!(read_build_id(&path).is_none());
}

// ── build_id_path ──────────────────────────────────────────────────────

#[test]
fn build_id_path_follows_debuginfod_convention() {
    // Arrange
    let id = BuildId {
        hex: "deadbeef01020304".to_string(),
        bytes: vec![0xde, 0xad, 0xbe, 0xef, 0x01, 0x02, 0x03, 0x04],
    };
    let root = PathBuf::from("/usr/lib/debug");
    // Act
    let path = build_id_path(&root, &id);
    // Assert: .build-id/XX/YYYYYY format
    let s = path.to_string_lossy();
    assert!(s.contains(".build-id"), "must contain .build-id: {s}");
    assert!(s.contains("de"), "first-byte prefix must appear: {s}");
    assert!(s.contains("adbeef01020304"), "remainder must follow: {s}");
}

// ── scan_debug_root ────────────────────────────────────────────────────

#[test]
fn scan_debug_root_returns_empty_on_nonexistent_dir() {
    // Arrange
    let dir = PathBuf::from("/tmp/sigmaos-dbgsyms-nosuchdir-scan");
    // Act + Assert
    assert!(scan_debug_root(&dir, 100).is_empty());
}

#[test]
fn scan_debug_root_finds_files_in_debug_tree() {
    // Arrange: mirror the layout scan_debug_root expects: <root>/usr/lib/debug/.build-id/
    let dir = tmp_dir("scandebug");
    let bid_dir = dir
        .join("usr")
        .join("lib")
        .join("debug")
        .join(".build-id")
        .join("ab");
    std::fs::create_dir_all(&bid_dir).unwrap();
    std::fs::write(bid_dir.join("cdef1234.debug"), b"fake").unwrap();
    // Act
    let files = scan_debug_root(&dir, 100);
    // Assert
    assert!(
        !files.is_empty(),
        "should find file in usr/lib/debug/.build-id tree"
    );
    std::fs::remove_dir_all(dir).ok();
}

// ── index_by_build_id ─────────────────────────────────────────────────

#[test]
fn index_by_build_id_maps_hex_to_path() {
    // Arrange
    let files = vec![
        SymbolFile {
            path: PathBuf::from("/usr/lib/debug/.build-id/de/adbeef.debug"),
            build_id: Some(BuildId {
                hex: "deadbeef".to_string(),
                bytes: vec![0xde, 0xad, 0xbe, 0xef],
            }),
            is_debug: true,
            size: 1024,
        },
        SymbolFile {
            path: PathBuf::from("/other.debug"),
            build_id: None,
            is_debug: false,
            size: 512,
        },
    ];
    // Act
    let index = index_by_build_id(&files);
    // Assert: only entry with build_id indexed
    assert_eq!(index.len(), 1);
    assert!(index.contains_key("deadbeef"));
}

#[test]
fn index_by_build_id_empty_input_returns_empty_map() {
    // Arrange + Act + Assert
    assert!(index_by_build_id(&[]).is_empty());
}

// ── debuginfod_urls ───────────────────────────────────────────────────

#[test]
fn debuginfod_urls_returns_without_panic() {
    // Arrange + Act + Assert: must not panic; empty vec is valid when unset
    let _urls = debuginfod_urls();
}

// ── sanity ────────────────────────────────────────────────────────────

#[test]
fn crate_links_and_runs() {
    assert_eq!(2 + 2, 4);
}
