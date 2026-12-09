// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Minimal ISO9660 image builder for archive tests (ADR-0017 D3/D7).
//!
//! There is no maintained ISO9660 *writer* crate worth vendoring for tests,
//! so this module emits just enough of the format for the reader in
//! `sovera-archive` to exercise: a Primary Volume Descriptor at sector 16, a
//! volume descriptor terminator, directory extents with ISO9660 records, and
//! Rock Ridge `NM` system-use fields carrying the real (non-mangled) names.
//! Joliet is not emitted and must be ignored by readers.

/// Sector size of the generated image.
const SECTOR: usize = 2048;
/// First allocatable sector: 0-15 system area, 16 PVD, 17 terminator.
const FIRST_EXTENT_SECTOR: u32 = 18;

/// One arena node of the in-memory directory tree.
struct Node {
    /// Real (Rock Ridge) component name; empty for the root.
    name: String,
    is_dir: bool,
    data: Vec<u8>,
    children: Vec<usize>,
    /// Parent arena index (`usize::MAX` for the root).
    parent: usize,
    extent_sector: u32,
    size: u32,
}

/// Builds a minimal ISO9660 image holding `entries` and returns its bytes.
///
/// Each entry is a `(path, contents)` pair; `/` in the path creates nested
/// directories and the final component is the file name. Entry order is
/// preserved in directory records. Names should be short ASCII: the ISO9660
/// name is the uppercased, `_`-substituted mangling of the path component
/// (with `;1` for files), while the Rock Ridge `NM` field preserves the real
/// name, which is what `sovera-archive`'s reader surfaces.
pub fn build_minimal_iso(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut nodes: Vec<Node> = vec![Node {
        name: String::new(),
        is_dir: true,
        data: Vec::new(),
        children: Vec::new(),
        parent: usize::MAX,
        extent_sector: 0,
        size: 0,
    }];

    for (path, contents) in entries {
        let components: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        if components.is_empty() {
            continue;
        }
        let mut current = 0usize;
        for (index, component) in components.iter().enumerate() {
            let is_leaf = index + 1 == components.len();
            let existing = nodes[current]
                .children
                .iter()
                .copied()
                .find(|child| nodes[*child].name == *component);
            let child = match existing {
                Some(child) => child,
                None => {
                    nodes.push(Node {
                        name: (*component).to_owned(),
                        is_dir: !is_leaf,
                        data: Vec::new(),
                        children: Vec::new(),
                        parent: current,
                        extent_sector: 0,
                        size: 0,
                    });
                    let child = nodes.len() - 1;
                    nodes[current].children.push(child);
                    child
                }
            };
            if is_leaf {
                nodes[child].data = contents.to_vec();
                nodes[child].size = contents.len() as u32;
            }
            current = child;
        }
    }

    // Measure directory extents first: record lengths depend only on names,
    // so the emitted length is stable even though extent fields start at 0.
    let directories = breadth_first_dirs(&nodes);
    let mut cursor = FIRST_EXTENT_SECTOR;
    for &dir in &directories {
        let len = emit_dir(&nodes, dir).len();
        nodes[dir].extent_sector = cursor;
        nodes[dir].size = len as u32;
        cursor += sector_count(len.max(1));
    }
    // File extents follow, in the same breadth-first directory order.
    for &dir in &directories {
        let children = nodes[dir].children.clone();
        for child in children {
            if !nodes[child].is_dir {
                nodes[child].extent_sector = cursor;
                cursor += sector_count(nodes[child].data.len());
            }
        }
    }

    let total_sectors = (cursor as usize).max(18);
    let mut image = vec![0u8; total_sectors * SECTOR];

    // Primary Volume Descriptor (sector 16) plus terminator (sector 17).
    let pvd = 16 * SECTOR;
    image[pvd] = 1;
    image[pvd + 1..pvd + 6].copy_from_slice(b"CD001");
    image[pvd + 6] = 1;
    write_record(
        &mut image[pvd + 156..pvd + 156 + 34],
        &[0x00],
        None,
        nodes[0].extent_sector,
        nodes[0].size,
        true,
    );
    let term = 17 * SECTOR;
    image[term] = 255;
    image[term + 1..term + 6].copy_from_slice(b"CD001");
    image[term + 6] = 1;

    for &dir in &directories {
        let bytes = emit_dir(&nodes, dir);
        let start = nodes[dir].extent_sector as usize * SECTOR;
        image[start..start + bytes.len()].copy_from_slice(&bytes);
    }
    for node in &nodes {
        if !node.is_dir && !node.data.is_empty() {
            let start = node.extent_sector as usize * SECTOR;
            image[start..start + node.data.len()].copy_from_slice(&node.data);
        }
    }
    image
}

/// Directory arena indices in breadth-first order (root first).
fn breadth_first_dirs(nodes: &[Node]) -> Vec<usize> {
    let mut order = vec![0usize];
    let mut index = 0;
    while index < order.len() {
        let current = order[index];
        index += 1;
        for &child in &nodes[current].children {
            if nodes[child].is_dir {
                order.push(child);
            }
        }
    }
    order
}

fn sector_count(bytes: usize) -> u32 {
    bytes.div_ceil(SECTOR) as u32
}

/// Emits one directory extent: `.` and `..` records, then child records,
/// padded so no record crosses a sector boundary.
fn emit_dir(nodes: &[Node], dir: usize) -> Vec<u8> {
    let node = &nodes[dir];
    let parent_index = if node.parent == usize::MAX {
        dir
    } else {
        node.parent
    };
    let parent = &nodes[parent_index];

    let mut out: Vec<u8> = Vec::new();
    let push = |out: &mut Vec<u8>, record: &[u8]| {
        let offset_in_sector = out.len() % SECTOR;
        if offset_in_sector + record.len() > SECTOR {
            out.resize(out.len() + (SECTOR - offset_in_sector), 0);
        }
        out.extend_from_slice(record);
    };

    let mut scratch = [0u8; 512];
    let len = write_record(
        &mut scratch,
        &[0x00],
        None,
        node.extent_sector,
        node.size,
        true,
    );
    push(&mut out, &scratch[..len]);
    let len = write_record(
        &mut scratch,
        &[0x01],
        None,
        parent.extent_sector,
        parent.size,
        true,
    );
    push(&mut out, &scratch[..len]);

    for &child in &node.children {
        let child_node = &nodes[child];
        let iso_name = iso_component(&child_node.name, child_node.is_dir);
        let len = write_record(
            &mut scratch,
            &iso_name,
            Some(child_node.name.as_bytes()),
            child_node.extent_sector,
            child_node.size,
            child_node.is_dir,
        );
        push(&mut out, &scratch[..len]);
    }
    out
}

/// Uppercase-mangled ISO9660 component name (`;1` version suffix for files).
fn iso_component(name: &str, is_dir: bool) -> Vec<u8> {
    let mangle = |segment: &str| -> String {
        segment
            .chars()
            .map(|c| {
                let upper = c.to_ascii_uppercase();
                if upper.is_ascii_alphanumeric() || upper == '_' {
                    upper
                } else {
                    '_'
                }
            })
            .collect()
    };
    if is_dir {
        return mangle(name).into_bytes();
    }
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{}.{};1", mangle(stem), mangle(ext)),
        _ => format!("{};1", mangle(name)),
    }
    .into_bytes()
}

/// Writes one directory record into `buf` and returns its (even) length.
fn write_record(
    buf: &mut [u8],
    iso_name: &[u8],
    rock_ridge_name: Option<&[u8]>,
    extent_sector: u32,
    size: u32,
    is_dir: bool,
) -> usize {
    let rr_len = rock_ridge_name.map_or(0, |name| 5 + name.len());
    let mut len = 33 + iso_name.len() + rr_len;
    if len % 2 == 1 {
        len += 1;
    }
    buf[..len].fill(0);
    buf[0] = len as u8;
    buf[2..6].copy_from_slice(&extent_sector.to_le_bytes());
    buf[6..10].copy_from_slice(&extent_sector.to_be_bytes());
    buf[10..14].copy_from_slice(&size.to_le_bytes());
    buf[14..18].copy_from_slice(&size.to_be_bytes());
    // 2024-01-01 00:00:00 (years since 1900, UTC marker 0).
    buf[18..25].copy_from_slice(&[124, 1, 1, 0, 0, 0, 0]);
    buf[25] = if is_dir { 2 } else { 0 };
    buf[28..30].copy_from_slice(&1u16.to_le_bytes());
    buf[30..32].copy_from_slice(&1u16.to_be_bytes());
    buf[32] = iso_name.len() as u8;
    buf[33..33 + iso_name.len()].copy_from_slice(iso_name);
    if let Some(name) = rock_ridge_name {
        let start = 33 + iso_name.len();
        buf[start] = b'N';
        buf[start + 1] = b'M';
        buf[start + 2] = (5 + name.len()) as u8;
        buf[start + 3] = 1; // version
        buf[start + 4] = 0; // flags: not continued
        buf[start + 5..start + 5 + name.len()].copy_from_slice(name);
    }
    len
}

#[cfg(test)]
mod tests {
    use super::build_minimal_iso;

    #[test]
    fn minimal_iso_has_a_primary_volume_descriptor() {
        let image =
            build_minimal_iso(&[("hello.txt", b"hello iso\n"), ("sub/nested.txt", b"nested")]);
        assert!(image.len() >= 18 * 2048);
        assert_eq!(image[32768], 1);
        assert_eq!(&image[32769..32774], b"CD001");
        let text = String::from_utf8_lossy(&image);
        assert!(text.contains("hello iso\n") && text.contains("nested"));
    }
}
