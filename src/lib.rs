#![forbid(unsafe_code)]
//! SigmaOS-debug-symbol-management — debug symbol inventory & lookup.
//!
//! Parses ELF build-ids, debuginfod config, and scans
//! /usr/lib/debug + .build-id dirs for matching symbols.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct BuildId {
    pub hex: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct SymbolFile {
    pub path: PathBuf,
    pub build_id: Option<BuildId>,
    pub is_debug: bool, // under /usr/lib/debug or has .debug_ sections
    pub size: u64,
}

/// Read ELF build-id note (.note.gnu.build-id).
/// Format: namesz(4) descsz(4) type(4) name "GNU\0" desc bytes.
/// Search whole file for "GNU\0" note pattern (section-header-free).
pub fn read_build_id(path: &Path) -> Option<BuildId> {
    let data = std::fs::read(path).ok()?;
    if data.len() < 16 || &data[0..4] != b"\x7fELF" {
        return None;
    }
    // Scan for .note.gnu.build-id section via section headers.
    // ELF64: e_shoff @0x28, e_shentsize @0x3a, e_shnum @0x3c, e_shstrndx @0x3e
    let is64 = data[4] == 2;
    let (shoff, shentsize, shnum) = if is64 {
        let u16 = |o: usize| u16::from_le_bytes([data[o], data[o + 1]]);
        let u64v = |o: usize| u64::from_le_bytes(data[o..o + 8].try_into().unwrap());
        (u64v(0x28) as usize, u16(0x3a) as usize, u16(0x3c) as usize)
    } else {
        let u16 = |o: usize| u16::from_le_bytes([data[o], data[o + 1]]);
        let u32v = |o: usize| u32::from_le_bytes(data[o..o + 4].try_into().unwrap());
        (u32v(0x20) as usize, u16(0x2e) as usize, u16(0x30) as usize)
    };
    if shoff == 0 || shnum == 0 || shentsize < 40 {
        return None;
    }
    // Find .note.gnu.build-id section name.
    // Read shstrtab first (last section usually).
    let sh = |i: usize| -> Option<&[u8]> {
        let off = shoff + i * shentsize;
        if off + shentsize > data.len() {
            return None;
        }
        Some(&data[off..off + shentsize])
    };
    let get_u32 = |b: &[u8], is64: bool, o: usize| -> u64 {
        if is64 {
            u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
        } else {
            u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64
        }
    };
    let shstrndx = if is64 {
        u16::from_le_bytes([data[0x3e], data[0x3f]]) as usize
    } else {
        u16::from_le_bytes([data[0x32], data[0x33]]) as usize
    };
    let strtab_sec = sh(shstrndx)?;
    let str_off = get_u32(strtab_sec, is64, if is64 { 0x18 } else { 0x10 }) as usize;
    let str_size = get_u32(strtab_sec, is64, if is64 { 0x20 } else { 0x14 }) as usize;
    let strtab = &data[str_off..str_off + str_size];
    let name_of = |sec: &[u8]| -> String {
        let name_off = u32::from_le_bytes(sec[0..4].try_into().unwrap()) as usize;
        let end = strtab[name_off..].iter().position(|&b| b == 0).unwrap_or(0) + name_off;
        String::from_utf8_lossy(&strtab[name_off..end]).into_owned()
    };
    for i in 0..shnum {
        let sec = match sh(i) {
            Some(s) => s,
            None => continue,
        };
        if name_of(sec) != ".note.gnu.build-id" {
            continue;
        }
        let off = get_u32(sec, is64, if is64 { 0x18 } else { 0x10 }) as usize;
        let size = get_u32(sec, is64, if is64 { 0x20 } else { 0x14 }) as usize;
        let note = &data[off..off + size];
        // Parse note: namesz descsz type | name | desc
        let namesz = u32::from_le_bytes(note[0..4].try_into().unwrap()) as usize;
        let descsz = u32::from_le_bytes(note[4..8].try_into().unwrap()) as usize;
        let name_start = 12;
        let desc_start = name_start + ((namesz + 3) & !3);
        if desc_start + descsz > note.len() {
            return None;
        }
        let desc = &note[desc_start..desc_start + descsz];
        return Some(BuildId {
            hex: desc.iter().map(|b| format!("{b:02x}")).collect(),
            bytes: desc.to_vec(),
        });
    }
    None
}

/// .build-id path for a build id: /usr/lib/debug/.build-id/xx/rest
pub fn build_id_path(root: &Path, id: &BuildId) -> PathBuf {
    let h = &id.hex;
    if h.len() < 4 {
        return root.join("usr/lib/debug/.build-id");
    }
    root.join(format!("usr/lib/debug/.build-id/{}/{}", &h[..2], &h[2..]))
}

/// debuginfod config paths.
pub fn debuginfod_urls() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(v) = std::env::var("DEBUGINFOD_URLS") {
        out.extend(v.split_whitespace().map(str::to_string));
    }
    for p in ["/etc/debuginfod/urls", "/etc/debuginfod.conf"] {
        if let Ok(t) = std::fs::read_to_string(p) {
            out.extend(
                t.lines()
                    .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
                    .map(str::to_string),
            );
        }
    }
    out
}

/// Scan a debug root for files, indexed by build-id when present.
pub fn scan_debug_root(root: &Path, max: usize) -> Vec<SymbolFile> {
    let mut out = Vec::new();
    let build_id_dir = root.join("usr/lib/debug/.build-id");
    let mut stack = vec![build_id_dir];
    while let Some(dir) = stack.pop() {
        if out.len() >= max {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(SymbolFile {
                    path: p.clone(),
                    build_id: read_build_id(&p),
                    is_debug: true,
                    size: e.metadata().map(|m| m.len()).unwrap_or(0),
                });
                if out.len() >= max {
                    break;
                }
            }
        }
    }
    out
}

/// Index debug files by build-id hex.
pub fn index_by_build_id(files: &[SymbolFile]) -> BTreeMap<String, PathBuf> {
    let mut out = BTreeMap::new();
    for f in files {
        if let Some(b) = &f.build_id {
            out.insert(b.hex.clone(), f.path.clone());
        }
    }
    out
}

/// Check if debuginfod is reachable (HEAD request).
pub fn check_debuginfod(urls: &[String]) -> Vec<(String, bool)> {
    urls.iter()
        .map(|u| {
            let reachable = std::process::Command::new("curl")
                .args(["-sfI", "--max-time", "5"])
                .arg(u)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            (u.clone(), reachable)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_id_from_elf() {
        // /bin/ls or any ELF with build-id
        for p in ["/bin/ls", "/usr/bin/ls", "/bin/bash"] {
            if let Ok(id) = std::fs::metadata(p) {
                let _ = id;
                if let Some(b) = read_build_id(Path::new(p)) {
                    assert!(!b.hex.is_empty());
                    assert!(b.hex.len() % 2 == 0);
                    return;
                }
            }
        }
        // synthetic minimal check: parser returns None for garbage
        assert!(read_build_id(Path::new("/etc/hostname")).is_none());
    }

    #[test]
    fn build_id_path_layout() {
        let id = BuildId {
            hex: "abcdef123456".into(),
            bytes: vec![],
        };
        let p = build_id_path(Path::new("/"), &id);
        assert_eq!(p, PathBuf::from("/usr/lib/debug/.build-id/ab/cdef123456"));
    }

    #[test]
    fn index_lookup() {
        let files = vec![SymbolFile {
            path: PathBuf::from("/dbg/ab/cdef"),
            build_id: Some(BuildId {
                hex: "abcdef".into(),
                bytes: vec![],
            }),
            is_debug: true,
            size: 1,
        }];
        let idx = index_by_build_id(&files);
        assert_eq!(idx.get("abcdef").unwrap(), &PathBuf::from("/dbg/ab/cdef"));
    }
}
