//! Writing an edited FBX by patching the bytes it was read from.
//!
//! Re-serializing the node tree loses things the tree doesn't hold. The one that matters most is the
//! 16-byte code in the footer: Autodesk's FBX SDK (so Unity too) checks it against the file's
//! creation time and reports "File is corrupted" when it doesn't match. Array compression, the
//! terminators of empty blocks and the exact byte behind a `C` attribute go the same way. So nothing
//! is re-serialized: only edited attributes are replaced, and the offsets behind them are shifted.

use std::collections::{BTreeSet, HashMap};
use std::io::Write as _;
use std::ops::Range;

use anyhow::{Context, Result, bail, ensure};
use fbxcel::low::v7400::AttributeValue;
use fbxcel::tree::v7400::{NodeId, Tree};

/// The magic string and the version number.
const FILE_HEADER_LEN: usize = 27;
/// Node headers have 64-bit fields from this version on.
const WIDE_VERSION: u32 = 7500;
/// The last bytes of every binary FBX.
const END_MAGIC: [u8; 16] = [
    0xf8, 0x5a, 0x8c, 0x6a, 0xde, 0xf5, 0xd9, 0x7e, 0xec, 0xe9, 0x0c, 0xe3, 0x75, 0x8f, 0x29, 0x0b,
];
/// Version number, 120 zeros and [`END_MAGIC`].
const FOOTER_TAIL_LEN: usize = 4 + 120 + 16;
/// The footer code `fbxcel` writes into every file, which is right for none. Files this crate wrote
/// before it patched bytes carry it.
const PLACEHOLDER_CODE: [u8; 16] = [
    0xf0, 0xb1, 0xa2, 0x03, 0xd4, 0xc5, 0xd6, 0x67, 0xb8, 0x79, 0xfa, 0x8b, 0x1c, 0xfd, 0x2e, 0x7f,
];

/// The attributes of each edited node, by index.
pub(crate) type Edited = HashMap<NodeId, BTreeSet<usize>>;

/// Replacement of a range of the source.
struct Patch {
    range: Range<usize>,
    bytes: Vec<u8>,
}

/// `source` with the attributes in `edited` replaced by their values in
/// `tree`, which must be the tree parsed from `source`.
pub(crate) fn write(source: &[u8], tree: &Tree, edited: &Edited) -> Result<Vec<u8>> {
    let layout = Layout::scan(source, tree, edited)?;
    let mut patches = layout.patches;

    // Every later node's end moves by what the patches before it added.
    let mut moves = Vec::with_capacity(patches.len());
    let mut shift = 0i64;
    for p in &patches {
        shift += p.bytes.len() as i64 - p.range.len() as i64;
        moves.push((p.range.end, shift));
    }
    let moved = |offset: usize| {
        let before = moves.partition_point(|&(end, _)| end <= offset);
        let shift = before.checked_sub(1).map_or(0, |i| moves[i].1);
        (offset as i64 + shift) as u64
    };
    let new_nodes_end = moved(layout.nodes_end) as usize;

    let mut fields = layout.lengths;
    if shift != 0 {
        fields.extend(layout.ends.iter().map(|&(at, end)| (at, moved(end))));
    }
    for (at, value) in fields {
        let bytes = if layout.wide {
            value.to_le_bytes().to_vec()
        } else {
            u32::try_from(value)
                .context("the edited FBX is too large for its format version (4 GiB)")?
                .to_le_bytes()
                .to_vec()
        };
        patches.push(Patch {
            range: at..at + bytes.len(),
            bytes,
        });
    }
    patches.extend(footer_patches(
        source,
        tree,
        layout.nodes_end,
        new_nodes_end,
    ));
    patches.sort_by_key(|p| p.range.start);

    let mut out = Vec::with_capacity(source.len());
    let mut copied = 0;
    for p in &patches {
        out.extend_from_slice(&source[copied..p.range.start]);
        out.extend_from_slice(&p.bytes);
        copied = p.range.end;
    }
    out.extend_from_slice(&source[copied..]);
    Ok(out)
}

/// Where the parts of `source` that an edit changes are.
struct Layout {
    wide: bool,
    /// New bytes of the edited attributes, in file order.
    patches: Vec<Patch>,
    /// (position, new value) of the attribute-list length of nodes with a resized attribute.
    lengths: Vec<(usize, u64)>,
    /// (position, value) of every node's end offset.
    ends: Vec<(usize, usize)>,
    /// End of the top-level node list, terminator included.
    nodes_end: usize,
}

impl Layout {
    /// Nodes are stored in the order a depth-first walk of the tree visits them, so one pass over
    /// the bytes and the tree together pairs them up.
    fn scan(source: &[u8], tree: &Tree, edited: &Edited) -> Result<Self> {
        let mut r = Reader { source, pos: 23 };
        let wide = r.u32()? >= WIDE_VERSION;
        let mut layout = Self {
            wide,
            patches: Vec::new(),
            lengths: Vec::new(),
            ends: Vec::new(),
            nodes_end: 0,
        };
        let mut nodes = preorder(tree);
        let mut open: Vec<usize> = Vec::new();
        debug_assert_eq!(r.pos, FILE_HEADER_LEN);
        loop {
            // A node without a terminator ends where its header says.
            while open.last() == Some(&r.pos) {
                open.pop();
            }
            let header = r.pos;
            let end = r.offset(wide)?;
            let attributes = r.offset(wide)?;
            let length_at = r.pos;
            let length = r.offset(wide)?;
            let name = usize::from(r.take(1)?[0]);
            if (end, attributes, length, name) == (0, 0, 0, 0) {
                if open.pop().is_none() {
                    break;
                }
                continue;
            }
            r.take(name)?;
            layout.ends.push((header, end));
            let node = nodes.next().context("FBX tree lost a node")?;
            let body = r.pos;
            let mut new_length = length as i64;
            // Most nodes are not edited, and need no look at their attributes.
            for &index in edited.get(&node).into_iter().flatten() {
                r.pos = body;
                for _ in 0..index {
                    r.attribute()?;
                }
                let start = r.pos;
                let compressed = r.attribute()?;
                let value = node.to_handle(tree).attributes().get(index);
                let bytes = encode(value.context("edited attribute is gone")?, compressed)?;
                new_length += bytes.len() as i64 - (r.pos - start) as i64;
                layout.patches.push(Patch {
                    range: start..r.pos,
                    bytes,
                });
            }
            if new_length != length as i64 {
                layout.lengths.push((length_at, new_length as u64));
            }
            r.pos = body;
            r.take(length)?;
            open.push(end);
        }
        ensure!(nodes.next().is_none(), "FBX tree gained a node");
        layout.nodes_end = r.pos;
        Ok(layout)
    }
}

fn preorder(tree: &Tree) -> impl Iterator<Item = NodeId> + '_ {
    let mut stack = vec![tree.root().children()];
    std::iter::from_fn(move || {
        loop {
            match stack.last_mut()?.next() {
                Some(node) => {
                    stack.push(node.children());
                    return Some(node.node_id());
                }
                None => {
                    stack.pop();
                }
            }
        }
    })
}

struct Reader<'a> {
    source: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let rest = self.source.get(self.pos..).unwrap_or_default();
        let bytes = rest.get(..len).context("unexpected end of FBX data")?;
        self.pos += len;
        Ok(bytes)
    }

    fn u32(&mut self) -> Result<u32> {
        let mut bytes = [0; 4];
        bytes.copy_from_slice(self.take(4)?);
        Ok(u32::from_le_bytes(bytes))
    }

    /// A node header field: 64-bit in `wide` files, 32-bit otherwise.
    fn offset(&mut self, wide: bool) -> Result<usize> {
        let low = u64::from(self.u32()?);
        let high = if wide { u64::from(self.u32()?) } else { 0 };
        usize::try_from(high << 32 | low).context("FBX offset out of range")
    }

    /// Step over one attribute; true if it is a compressed array.
    fn attribute(&mut self) -> Result<bool> {
        let len = match self.take(1)?[0] {
            b'C' => 1,
            b'Y' => 2,
            b'I' | b'F' => 4,
            b'L' | b'D' => 8,
            b'S' | b'R' => self.u32()? as usize,
            b'b' | b'i' | b'l' | b'f' | b'd' => {
                self.u32()?;
                let encoding = self.u32()?;
                let len = self.u32()? as usize;
                self.take(len)?;
                return Ok(encoding != 0);
            }
            code => bail!("unknown FBX attribute type {code:#04x}"),
        };
        self.take(len)?;
        Ok(false)
    }
}

fn encode(value: &AttributeValue, compress: bool) -> Result<Vec<u8>> {
    let tagged = |code: u8, bytes: &[u8]| [&[code], bytes].concat();
    let length = |len: usize| Ok::<_, anyhow::Error>(u32::try_from(len)?.to_le_bytes());
    Ok(match value {
        AttributeValue::I32(v) => tagged(b'I', &v.to_le_bytes()),
        AttributeValue::I64(v) => tagged(b'L', &v.to_le_bytes()),
        AttributeValue::F64(v) => tagged(b'D', &v.to_le_bytes()),
        AttributeValue::String(v) => [&b"S"[..], &length(v.len())?, v.as_bytes()].concat(),
        AttributeValue::ArrI32(v) => {
            let mut data: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
            if compress {
                let level = flate2::Compression::default();
                let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), level);
                zlib.write_all(&data)?;
                data = zlib.finish()?;
            }
            let encoding = u32::from(compress).to_le_bytes();
            [
                &b"i"[..],
                &length(v.len())?,
                &encoding,
                &length(data.len())?,
                &data,
            ]
            .concat()
        }
        other => bail!("writing an edited {:?} is not supported", other.type_()),
    })
}

/// The footer is `code | zeros | version | 120 zeros | END_MAGIC`, the zeros placing the version at a
/// fixed offset modulo 16. Realign it if the nodes before it moved, and give files with the
/// placeholder code their real one. A footer of any other shape is left alone.
fn footer_patches(
    source: &[u8],
    tree: &Tree,
    nodes_end: usize,
    new_nodes_end: usize,
) -> Vec<Patch> {
    let Some(footer) = source.get(nodes_end..) else {
        return Vec::new();
    };
    let Some(zeros) = footer.len().checked_sub(16 + FOOTER_TAIL_LEN) else {
        return Vec::new();
    };
    let padding = 16..16 + zeros;
    if !footer.ends_with(&END_MAGIC) || footer[padding.clone()].iter().any(|&b| b != 0) {
        return Vec::new();
    }
    let mut patches = Vec::new();
    if footer.starts_with(&PLACEHOLDER_CODE)
        && let Some(code) = creation_time(tree).and_then(footer_code)
    {
        patches.push(Patch {
            range: nodes_end..nodes_end + 16,
            bytes: code.to_vec(),
        });
    }
    let wanted = (nodes_end + zeros) % 16;
    if (new_nodes_end + zeros) % 16 != wanted {
        // At least four, as every writer leaves.
        let len = (4..20).find(|n| (new_nodes_end + n) % 16 == wanted);
        patches.push(Patch {
            range: nodes_end + padding.start..nodes_end + padding.end,
            bytes: vec![0; len.unwrap_or(zeros)],
        });
    }
    patches
}

/// The top-level `CreationTime`, `1970-01-01 10:00:00:000`.
fn creation_time(tree: &Tree) -> Option<&str> {
    let node = tree.root().children().find(|n| n.name() == "CreationTime");
    match node?.attributes().first()? {
        AttributeValue::String(s) => Some(s),
        _ => None,
    }
}

/// The footer code belonging to a creation time.
fn footer_code(time: &str) -> Option<[u8; 16]> {
    const SEED: [u8; 16] = [
        0x58, 0xab, 0xa9, 0xf0, 0x6c, 0xa2, 0xd8, 0x3f, 0x4d, 0x47, 0x49, 0xa3, 0xb4, 0xb2, 0xe7,
        0x3d,
    ];
    const KEY: [u8; 16] = [
        0xe2, 0x4f, 0x7b, 0x5f, 0xcd, 0xe4, 0xc8, 0x6d, 0xdb, 0xd8, 0xfb, 0xd7, 0x40, 0x58, 0xc6,
        0x78,
    ];
    let shape = "dddd-dd-dd dd:dd:dd:ddd";
    let matches = time.len() == shape.len()
        && time.bytes().zip(shape.bytes()).all(|(t, s)| match s {
            b'd' => t.is_ascii_digit(),
            s => t == s,
        });
    if !matches {
        return None;
    }
    let (year, month, day) = (&time[0..4], &time[5..7], &time[8..10]);
    let (hour, minute, second) = (&time[11..13], &time[14..16], &time[17..19]);
    let hundredths = &time[20..22];
    let mixed = [second, month, hour, day, hundredths, year, minute].concat();
    let mut code = SEED;
    for key in [mixed.as_bytes(), &KEY, mixed.as_bytes()] {
        let mut carry = 64;
        for (byte, k) in code.iter_mut().zip(key) {
            *byte ^= carry ^ k;
            carry = *byte;
        }
    }
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The constant pair Blender's exporter writes into every file.
    #[test]
    fn footer_code_matches_a_known_file() {
        assert_eq!(
            footer_code("1970-01-01 10:00:00:000"),
            Some([
                0xfa, 0xbc, 0xab, 0x09, 0xd0, 0xc8, 0xd4, 0x66, 0xb1, 0x76, 0xfb, 0x83, 0x1c, 0xf7,
                0x26, 0x7e
            ])
        );
        assert_eq!(footer_code("1970-01-01"), None);
        assert_eq!(footer_code("1970-01-01T10:00:00:000"), None);
    }
}
