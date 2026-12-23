//! Surgical, round-trip-safe editing of Unity YAML assets.
//!
//! [`UnityFile`](crate::UnityFile) is a *reader*: it parses each document body with `yaml-rust2`,
//! which discards formatting, key order, and the non-standard `--- !u!<class> &<fileID>` headers —
//! so re-emitting from the parsed model would rewrite the whole file and churn every byte. That is
//! exactly what you must **not** do to a Unity asset: a rewrite that reorders keys or drops a
//! `&fileID` anchor silently breaks every cross-asset reference (`{fileID: N, guid: G}`) pointing at
//! it, and produces a noisy, unreviewable diff.
//!
//! [`EditableUnityFile`] instead holds the file as raw text and edits it by **span-splicing**: it
//! locates the exact byte range of the value a caller wants to change and replaces *only* that
//! range. Everything else — fileIDs, GUID references, indentation, key order, the `%YAML`/`%TAG`
//! preamble, trailing whitespace, line endings — is preserved byte-for-byte, because it is never
//! touched. After every edit the result is re-parsed with [`UnityFile::parse`] so a splice that
//! produced malformed YAML fails loudly (and legibly, for an agent) rather than writing a broken
//! asset.
//!
//! `yaml-rust2` 0.11 exposes no source spans on parsed nodes, so the locator is a small
//! indentation-aware scanner over the raw text rather than a reuse of the parser. Unity's
//! serialization is regular enough (two-space indents, `key: value` lines, inline *flow* maps for
//! references, `- ` sequence members at the parent indent) that this stays compact.
//!
//! # Scope
//!
//! Supported edits: replacing a **scalar** value at a path (including a subfield *inside* a flow
//! map, e.g. a reference's `guid`/`fileID`), and replacing a whole **reference** (`{fileID, …}`).
//! Paths descend through nested mappings (`Key`) and sequences (`Index`).
//!
//! On top of the value edits sit a small set of **structural** edits, still span-based and still
//! leaving every untouched byte alone: removing a whole document ([`remove_document`]),
//! swapping a document's body for new text while keeping its `&fileID` header — and therefore
//! every reference to it — intact ([`replace_document_body`]), appending a new document
//! ([`append_document`]), and appending to / removing from a **block sequence** such as a
//! `GameObject`'s `m_Component` list or a `Transform`'s `m_Children`
//! ([`append_sequence_item`], [`remove_sequence_item`]). These are what a prefab-level rewrite
//! (strip a subtree, swap one component type for another, bolt on a new component) needs; adding
//! or removing *mapping keys* is still out of scope — a body that needs a different key set is
//! regenerated whole and swapped in with `replace_document_body`.
//!
//! [`remove_document`]: EditableUnityFile::remove_document
//! [`replace_document_body`]: EditableUnityFile::replace_document_body
//! [`append_document`]: EditableUnityFile::append_document
//! [`append_sequence_item`]: EditableUnityFile::append_sequence_item
//! [`remove_sequence_item`]: EditableUnityFile::remove_sequence_item
//!
//! ```
//! use avatar_unity_yaml::{EditableUnityFile, Scalar, parse_path};
//!
//! let text = "\
//! %YAML 1.1
//! %TAG !u! tag:unity3d.com,2011:
//! --- !u!114 &11400000
//! MonoBehaviour:
//!   m_Script: {fileID: 11500000, guid: abcdef0123456789abcdef0123456789, type: 3}
//!   m_Name: Parameters
//! ";
//! let mut file = EditableUnityFile::parse(text)?;
//! let doc = file.doc_by_file_id(11400000).unwrap();
//! file.set_scalar(doc, &parse_path("m_Name"), Scalar::Str("Params2"))?;
//! // The m_Script line — fileID, guid and all — is untouched, byte-for-byte.
//! assert!(file.text().contains("m_Name: Params2"));
//! assert!(file.text().contains("guid: abcdef0123456789abcdef0123456789"));
//! # anyhow::Ok(())
//! ```

use std::ops::Range;

use anyhow::{Context, Result, bail};

use yaml_rust2::YamlLoader;

use crate::{QUOTE_INDENT, UnityFile, parse_header};

/// A scalar value to write, rendered the way Unity serializes it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Scalar<'a> {
    /// An integer (`m_Type: 2`).
    Int(i64),
    /// A float. Integral values print bare (`0`, not `0.0`), matching Unity.
    Float(f64),
    /// A boolean. Unity serializes bools as `1`/`0`, so that is what is written.
    Bool(bool),
    /// A string, written the way Unity writes it: plain where YAML allows (the common case for
    /// `m_Name`, GUIDs, hierarchy paths), quoted otherwise (see [`quote_scalar`]). Must not contain
    /// a newline.
    Str(&'a str),
}

impl Scalar<'_> {
    /// Render to the token Unity would write in block context.
    #[cfg(test)]
    fn render(&self) -> Result<String> {
        self.render_in(false)
    }

    /// Render to the exact token Unity would write; `flow` when the value sits inside a `{…}` map,
    /// where more characters need quoting.
    fn render_in(&self, flow: bool) -> Result<String> {
        Ok(match self {
            Scalar::Int(i) => i.to_string(),
            Scalar::Float(f) if !f.is_finite() => {
                bail!("{f} is not a finite number; Unity cannot load it")
            }
            Scalar::Float(f) => fmt_unity_f64(*f),
            Scalar::Bool(b) => if *b { "1" } else { "0" }.to_string(),
            Scalar::Str(s) => {
                if s.contains('\n') {
                    bail!("string value contains a newline; a scalar must be a single line");
                }
                quote(s, flow)
            }
        })
    }
}

/// Render a string as the YAML scalar Unity's serializer writes for it in a `key: value` line.
///
/// Unity's writer is libyaml: a string stays **plain** unless that would change how it reads back
/// (a leading indicator such as `@`/`'`/`{`, a `: ` or ` #` inside, leading/trailing spaces), then
/// it is **single-quoted**; control and non-ASCII characters force a **double-quoted** string with
/// `\u` escapes. Like Unity, it does *not* quote text that merely looks like a number or boolean,
/// and an empty string is written as nothing.
///
/// ```
/// use avatar_unity_yaml::quote_scalar;
///
/// assert_eq!(quote_scalar("Armature/Hat"), "Armature/Hat");
/// assert_eq!(quote_scalar("007"), "007");
/// assert_eq!(quote_scalar("Hat: red"), "'Hat: red'");
/// assert_eq!(quote_scalar("\u{5e3d}"), "\"\\u5E3D\"");
/// ```
pub fn quote_scalar(s: &str) -> String {
    quote(s, false)
}

fn quote(s: &str, flow: bool) -> String {
    if s.chars().any(|c| !(' '..='~').contains(&c)) {
        return double_quote(s);
    }
    let b = s.as_bytes();
    let blank_at = |i: usize| b.get(i).is_none_or(|c| *c == b' ');
    let leading = match b.first() {
        None => flow,
        Some(b' ') => true,
        Some(b'-' | b'?' | b':') => blank_at(1),
        Some(c) => b"#,[]{}&*!|>'\"%@`".contains(c),
    };
    let inner = b.iter().enumerate().any(|(i, c)| match c {
        b':' => flow || blank_at(i + 1),
        b'#' => i > 0 && b[i - 1] == b' ',
        b',' | b'?' | b'[' | b']' | b'{' | b'}' => flow,
        _ => false,
    });
    let marker = s.starts_with("---") || s.starts_with("...");
    if leading || inner || marker || s.ends_with(' ') {
        format!("'{}'", s.replace('\'', "''"))
    } else {
        s.to_string()
    }
}

fn double_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ' '..='~' => out.push(c),
            _ => out.push_str(&match c as u32 {
                n @ 0..=0xff => format!("\\x{n:02X}"),
                n @ 0x100..=0xffff => format!("\\u{n:04X}"),
                n => format!("\\U{n:08X}"),
            }),
        }
    }
    out.push('"');
    out
}

/// The text a raw scalar token stands for: quotes and escapes undone, wrapped lines folded.
fn decode_scalar(raw: &str) -> String {
    if !(raw.starts_with(['\'', '"', '|', '>']) || raw.contains('\n')) {
        return raw.to_string();
    }
    // As in the reader: a closing quote at column 0 has to be indented.
    let raw_indented = raw
        .replace("\n'", &format!("\n{QUOTE_INDENT}'"))
        .replace("\n\"", &format!("\n{QUOTE_INDENT}\""));
    YamlLoader::load_from_str(&format!("k: {raw_indented}\n"))
        .ok()
        .and_then(|docs| docs.first()?["k"].as_str().map(str::to_string))
        .unwrap_or_else(|| raw.to_string())
}

/// What kind of value [`EditableUnityFile::get`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueKind {
    /// A plain or quoted scalar.
    Scalar,
    /// An inline `{fileID: …}` reference.
    Reference,
    /// Any other mapping, inline (`{x: 0, y: 0}`) or block.
    Mapping,
    /// A list, inline (`[]`) or block.
    Sequence,
}

impl ValueKind {
    /// Lower-case name, for reports.
    pub fn as_str(self) -> &'static str {
        match self {
            ValueKind::Scalar => "scalar",
            ValueKind::Reference => "reference",
            ValueKind::Mapping => "mapping",
            ValueKind::Sequence => "sequence",
        }
    }
}

/// A value read by [`EditableUnityFile::get`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetValue {
    pub kind: ValueKind,
    /// The exact file text of the value (for a block, its lines without the final line ending).
    pub raw: String,
}

impl AssetValue {
    /// The string a scalar stands for, unquoted — what [`Scalar::Str`] would write back. `None`
    /// for anything but a scalar.
    pub fn scalar(&self) -> Option<String> {
        (self.kind == ValueKind::Scalar).then(|| decode_scalar(&self.raw))
    }
}

/// Render an `f64` the way Unity renders floats: an integral value as a bare integer (`0`, `-2`),
/// otherwise the shortest decimal that round-trips. Mirrors `avatar_anim_gen::yaml_emit::fmt_f32`
/// (kept here so this crate stays dependency-free of the generator).
fn fmt_unity_f64(v: f64) -> String {
    if v == v.trunc() && v.is_finite() && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// One segment of an edit path: a mapping key or a sequence index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seg {
    /// Descend into a mapping by key (`m_Script`, `parameters`).
    Key(String),
    /// Descend into a sequence by zero-based index.
    Index(usize),
}

/// Parse a `/`-separated path into [`Seg`]s. A purely numeric segment is an [`Index`](Seg::Index);
/// anything else is a [`Key`](Seg::Key). Empty segments (leading/trailing/double `/`) are dropped.
///
/// Unity mapping keys are never bare integers, so the numeric-is-index heuristic is unambiguous in
/// practice: `parameters/0/defaultValue` selects field `defaultValue` of the first `parameters`
/// element; `m_Script/guid` selects the `guid` inside the `m_Script` reference.
pub fn parse_path(s: &str) -> Vec<Seg> {
    s.split('/')
        .filter(|p| !p.is_empty())
        .map(|p| match p.parse::<usize>() {
            Ok(n) => Seg::Index(n),
            Err(_) => Seg::Key(p.to_string()),
        })
        .collect()
}

/// A located document within the file: its identity plus the byte ranges of its header line and
/// body. The byte ranges are private (they shift on every edit); identity is public.
#[derive(Debug, Clone)]
pub struct DocSpan {
    /// Unity class id from the `!u!<classID>` tag.
    pub class_id: u32,
    /// The `&<fileID>` anchor identifying this object within the file.
    pub file_id: i64,
    /// `true` if the header was marked `stripped`.
    pub stripped: bool,
    /// The top-level type key of the body (`MonoBehaviour`, `Transform`, …).
    pub type_name: String,
    /// The `--- !u!… &…` header line, including its trailing newline.
    header: Range<usize>,
    /// The document body: everything after the header line up to the next header (or EOF).
    body: Range<usize>,
}

impl DocSpan {
    /// Move by the distance from `from` to `to`.
    fn shift(&mut self, from: usize, to: usize) {
        for r in [&mut self.header, &mut self.body] {
            *r = r.start - from + to..r.end - from + to;
        }
    }

    /// The byte range of this document's header line in the file text.
    pub fn header_range(&self) -> Range<usize> {
        self.header.clone()
    }
    /// The byte range of this document's body in the file text.
    pub fn body_range(&self) -> Range<usize> {
        self.body.clone()
    }
}

/// A Unity YAML stream held as raw text for surgical, round-trip-safe edits. See the module docs.
#[derive(Debug, Clone)]
pub struct EditableUnityFile {
    text: String,
    docs: Vec<DocSpan>,
}

/// One logical line within a body, with byte offsets into the file text: a physical line plus any
/// lines Unity wrapped its value onto. `content_start` is the offset of the first non-space byte;
/// `end` excludes the trailing newline (and a `\r` before it); `next` is where the next line starts.
#[derive(Debug, Clone, Copy)]
struct Line {
    content_start: usize,
    end: usize,
    next: usize,
    indent: usize,
}

impl Line {
    fn nonblank(&self) -> bool {
        self.content_start < self.end
    }
}

/// Byte length of the leading `- ` markers (and the spaces after them) of a line's content.
fn dash_prefix(content: &str) -> usize {
    let mut at = 0;
    while content[at..].starts_with("- ") {
        at += 1;
        at += content[at..].len() - content[at..].trim_start_matches(' ').len();
    }
    at
}

/// Byte length of the quoted scalar `s` starts with, or `None` if it does not start with a quote or
/// is not closed.
fn quoted_len(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let q = *b.first().filter(|c| matches!(c, b'\'' | b'"'))?;
    let mut i = 1;
    while i < b.len() {
        if q == b'"' && b[i] == b'\\' {
            i += 1;
        } else if b[i] == q {
            if q == b'"' || b.get(i + 1) != Some(&q) {
                return Some(i + 1);
            }
            i += 1; // '' is an escaped quote
        }
        i += 1;
    }
    None
}

/// Offset of the `:` ending the mapping key `content` starts with, if it is a `key: value` line.
fn key_colon(content: &str) -> Option<usize> {
    if content.starts_with(['{', '[']) {
        return None;
    }
    let from = if content.starts_with(['\'', '"']) {
        quoted_len(content)?
    } else {
        0
    };
    let b = content.as_bytes();
    let colon = (from..b.len())
        .find(|&i| b[i] == b':' && matches!(b.get(i + 1), None | Some(b' ' | b'\r' | b'\n')))?;
    (from == 0 || colon == from).then_some(colon)
}

/// Scan the inline collection `s` starts with: the offsets of its top-level commas, and of its
/// closing bracket. `None` if it is not closed within `s`.
fn scan_flow(s: &str) -> Option<(Vec<usize>, usize)> {
    let b = s.as_bytes();
    let (mut depth, mut commas, mut i) = (0usize, Vec::new(), 0);
    let mut token_start = true; // a quote only opens a string at the start of a token
    while i < b.len() {
        match b[i] {
            b'\'' | b'"' if token_start => {
                i += quoted_len(&s[i..])?;
                token_start = false;
                continue;
            }
            b'{' | b'[' => {
                depth += 1;
                token_start = true;
            }
            b'}' | b']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some((commas, i));
                }
            }
            b',' => {
                if depth == 1 {
                    commas.push(i);
                }
                token_start = true;
            }
            b':' => token_start = true,
            b' ' | b'\r' | b'\n' => {}
            _ => token_start = false,
        }
        i += 1;
    }
    None
}

/// A located block sequence: the key's (empty or `[]`) value range, the indent its `- ` elements
/// sit at, each element's byte range (from its `- ` line start through its last continuation
/// line's newline), and the offset just past the block.
struct SeqLoc {
    key_value: Range<usize>,
    base: usize,
    elems: Vec<Range<usize>>,
    block_end: usize,
}

impl EditableUnityFile {
    /// Parse a Unity YAML stream for editing. Fails if the text is not a parseable Unity file (so a
    /// caller never edits something it has misread); the strict parse mirrors [`UnityFile::parse`].
    pub fn parse(text: &str) -> Result<Self> {
        // Validate up front: an editor that can't read the file shouldn't pretend to edit it.
        UnityFile::parse(text).context("parsing Unity YAML for editing")?;
        let docs = Self::compute_docs(text);
        Ok(EditableUnityFile {
            text: text.to_string(),
            docs,
        })
    }

    /// The located documents, in file order.
    pub fn documents(&self) -> &[DocSpan] {
        &self.docs
    }

    /// The index of the document with the given `&fileID`, if present.
    pub fn doc_by_file_id(&self, file_id: i64) -> Option<usize> {
        self.docs.iter().position(|d| d.file_id == file_id)
    }

    /// The current file text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Consume the editor, returning the edited text.
    pub fn into_string(self) -> String {
        self.text
    }

    /// Set the scalar value at `path` within document `doc` to `value`.
    ///
    /// `path` may end at a plain scalar (`m_Name`), a sequence-element field (`parameters/0/saved`),
    /// or a subfield inside an inline reference (`m_Script/guid`, `m_Script/fileID`). It is an error
    /// if the path resolves to a whole reference (`{…}`) or a nested block — use [`set_reference`]
    /// for the former, and a deeper path for the latter.
    ///
    /// [`set_reference`]: Self::set_reference
    pub fn set_scalar(&mut self, doc: usize, path: &[Seg], value: Scalar) -> Result<()> {
        let body = self.doc_body(doc)?;
        let lines = self.body_lines(&body);
        let vr = self.resolve_path(&lines, path)?;
        let current = &self.text[vr.clone()];
        if current.starts_with('{') {
            bail!(
                "path resolves to a reference ({{...}}); use set_reference to rewrite it, or append \
                 a subfield key (e.g. '.../guid')"
            );
        }
        if current.starts_with('[') {
            bail!("path resolves to a list ([...]), not a scalar");
        }
        if current.is_empty() && self.nested_block(&lines, vr.start).is_some() {
            bail!("path resolves to a nested block, not a scalar; extend the path to one value");
        }
        let in_flow = path.len() > 1
            && self
                .resolve_path(&lines, &path[..path.len() - 1])
                .is_ok_and(|parent| self.text[parent].starts_with('{'));
        let mut rendered = value.render_in(in_flow)?;
        if !rendered.is_empty() && self.text[..vr.start].ends_with(':') {
            rendered.insert(0, ' '); // `key:` with no trailing space
        }
        self.replace(vr, &rendered)
            .context("scalar edit produced malformed Unity YAML")
    }

    /// Replace the whole reference at `path` (an inline `{fileID: …}` or `{fileID: …, guid: …,
    /// type: …}` map) with a new one. `guid: None` writes a local reference (`{fileID: N}`); `Some`
    /// writes a cross-asset reference. This is the way to *re-target* a reference — re-point a
    /// `m_Script`, a mesh, a material, or an animation clip — and to add a `guid` a local reference
    /// did not have.
    pub fn set_reference(
        &mut self,
        doc: usize,
        path: &[Seg],
        file_id: i64,
        guid: Option<&str>,
        asset_type: i64,
    ) -> Result<()> {
        let body = self.doc_body(doc)?;
        let lines = self.body_lines(&body);
        let vr = self.resolve_path(&lines, path)?;
        if !is_reference(&self.text[vr.clone()]) {
            bail!(
                "target at path is not an inline reference ({{fileID: ...}}); use set_scalar for \
                 scalars"
            );
        }
        if let Some(g) = guid
            && !(g.len() == 32 && g.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            bail!("'{g}' is not a Unity GUID (32 hexadecimal digits)");
        }
        let rendered = match guid {
            Some(g) => format!("{{fileID: {file_id}, guid: {g}, type: {asset_type}}}"),
            None => format!("{{fileID: {file_id}}}"),
        };
        self.replace(vr, &rendered)
            .context("reference edit produced malformed Unity YAML")
    }

    /// Read the value at `path` in document `doc` — the counterpart of [`set_scalar`] for looking
    /// before editing. Unlike the setters it also accepts paths to a whole block (a list, a list
    /// element, a nested mapping); an empty path is the whole document body.
    ///
    /// [`set_scalar`]: Self::set_scalar
    pub fn get(&self, doc: usize, path: &[Seg]) -> Result<AssetValue> {
        let block = |kind, range: Range<usize>| AssetValue {
            kind,
            raw: self.text[range].trim_end_matches(['\r', '\n']).to_string(),
        };
        let body = self.doc_body(doc)?;
        if path.is_empty() {
            return Ok(block(ValueKind::Mapping, body));
        }
        let lines = self.body_lines(&body);
        let vr = match self.resolve_path(&lines, path) {
            Ok(vr) => vr,
            Err(e) => {
                // A list element that is a block mapping has no single value range.
                if let Some((Seg::Index(i), list)) = path.split_last()
                    && !list.is_empty()
                    && let Ok(loc) = self.locate_sequence(doc, list)
                    && let Some(elem) = loc.elems.get(*i)
                {
                    let text = self.text[elem.clone()].trim_start();
                    let inner = text
                        .strip_prefix('-')
                        .unwrap_or(text)
                        .trim_start_matches(' ');
                    let kind = if inner == "-" || inner.starts_with("- ") {
                        ValueKind::Sequence
                    } else {
                        ValueKind::Mapping
                    };
                    return Ok(block(kind, elem.clone()));
                }
                return Err(e);
            }
        };
        let raw = &self.text[vr.clone()];
        let kind = match raw.as_bytes().first() {
            None => {
                if let Some(nested) = self.nested_block(&lines, vr.start) {
                    let is_list = self.text[nested.clone()].trim_start().starts_with('-');
                    let kind = if is_list {
                        ValueKind::Sequence
                    } else {
                        ValueKind::Mapping
                    };
                    return Ok(block(kind, nested));
                }
                ValueKind::Scalar
            }
            Some(b'{') if is_reference(raw) => ValueKind::Reference,
            Some(b'{') => ValueKind::Mapping,
            Some(b'[') => ValueKind::Sequence,
            Some(_) => ValueKind::Scalar,
        };
        Ok(AssetValue {
            kind,
            raw: raw.to_string(),
        })
    }

    // ---- structural edits ---------------------------------------------------

    /// Remove document `doc` entirely (its `--- !u!… &…` header line and body). Nothing else
    /// moves; any *reference* to the removed fileID elsewhere in the file is left as-is (Unity
    /// treats a dangling local reference as `{fileID: 0}`), so callers stripping a component
    /// should also [`remove_sequence_item`](Self::remove_sequence_item) it from its owner's list.
    pub fn remove_document(&mut self, doc: usize) -> Result<()> {
        let d = self
            .docs
            .get(doc)
            .with_context(|| format!("document index {doc} out of range"))?;
        let range = d.header.start..d.body.end;
        self.replace(range, "")
            .context("document removal produced malformed Unity YAML")
    }

    /// Replace the **body** of document `doc` (everything after its header line) with `body`,
    /// keeping the `--- !u!<class> &<fileID>` header — and so the object's identity and every
    /// reference to it — exactly as it was. `body` must start with the top-level `Type:` line and
    /// end with a newline (one is added if missing). This is how a component is swapped for a
    /// different type at the same fileID (e.g. a `DynamicBone` MonoBehaviour re-typed as a
    /// `VRCPhysBone` one: same `&id`, same slot in the owning `GameObject`'s `m_Component`).
    ///
    /// The header's *class id* is not changed here; when the new body's class differs, pass the
    /// new class via [`retag_document`](Self::retag_document).
    pub fn replace_document_body(&mut self, doc: usize, body: &str) -> Result<()> {
        let d = self
            .docs
            .get(doc)
            .with_context(|| format!("document index {doc} out of range"))?;
        let mut new_body = body.to_string();
        if !new_body.ends_with('\n') {
            new_body.push('\n');
        }
        let range = d.body.clone();
        self.replace(range, &new_body)
            .context("document body replacement produced malformed Unity YAML")
    }

    /// Rewrite document `doc`'s header to `--- !u!<class_id> &<file_id>` (keeping a `stripped`
    /// marker if present). Use with [`replace_document_body`](Self::replace_document_body) when a
    /// document changes Unity class (rare — a MonoBehaviour swapped for another MonoBehaviour
    /// keeps class 114 and needs no retag).
    pub fn retag_document(&mut self, doc: usize, class_id: u32, file_id: i64) -> Result<()> {
        let d = self
            .docs
            .get(doc)
            .with_context(|| format!("document index {doc} out of range"))?;
        let stripped = if d.stripped { " stripped" } else { "" };
        let header = format!("--- !u!{class_id} &{file_id}{stripped}\n");
        let range = d.header.clone();
        self.replace(range, &header)
            .context("document retag produced malformed Unity YAML")
    }

    /// Append a new document `--- !u!<class_id> &<file_id>` with `body` (which must start with the
    /// top-level `Type:` line) at the end of the file. Returns the new document's index. Fails if
    /// `file_id` is already used by another document in the file.
    pub fn append_document(&mut self, class_id: u32, file_id: i64, body: &str) -> Result<usize> {
        if self.doc_by_file_id(file_id).is_some() {
            bail!("fileID {file_id} already exists in this file");
        }
        let mut chunk = String::new();
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            chunk.push('\n');
        }
        chunk.push_str(&format!("--- !u!{class_id} &{file_id}\n"));
        chunk.push_str(body);
        if !body.ends_with('\n') {
            chunk.push('\n');
        }
        let at = self.text.len();
        self.replace(at..at, &chunk)
            .context("document append produced malformed Unity YAML")?;
        self.doc_by_file_id(file_id)
            .context("appended document not found after re-parse")
    }

    /// Append one element to the block sequence at `path` in document `doc` (e.g.
    /// `m_Component`, `m_Children`, `colliders`). `item` is the element's text **without** the
    /// leading `- `; a multi-line item's continuation lines are re-indented under the element.
    /// An empty flow sequence (`key: []`) is converted to block form. Elements are written at the
    /// key's own indent, the way Unity serializes them.
    pub fn append_sequence_item(&mut self, doc: usize, path: &[Seg], item: &str) -> Result<()> {
        let loc = self.locate_sequence(doc, path)?;
        let pad = " ".repeat(loc.base);
        let mut rendered = String::new();
        for (i, line) in item.lines().enumerate() {
            if i == 0 {
                rendered.push_str(&format!("{pad}- {line}\n"));
            } else {
                rendered.push_str(&format!("{pad}  {line}\n"));
            }
        }
        let at = loc.block_end;
        if at > 0 && self.text.as_bytes()[at - 1] != b'\n' {
            rendered.insert(0, '\n');
        }
        let mut from = at;
        if loc.elems.is_empty() {
            // `key: []` -> `key:` + block: also drop the `[]` and the single space Unity puts
            // before it, keeping what follows on the key line.
            from = loc.key_value.start;
            if self.text[..from].ends_with(' ') {
                from -= 1;
            }
            rendered.insert_str(0, &self.text[loc.key_value.end..at]);
        }
        self.replace(from..at, &rendered)
            .context("sequence append produced malformed Unity YAML")
    }

    /// Remove element `index` from the block sequence at `path` in document `doc`. Removing the
    /// last remaining element leaves `key: []`.
    pub fn remove_sequence_item(&mut self, doc: usize, path: &[Seg], index: usize) -> Result<()> {
        let loc = self.locate_sequence(doc, path)?;
        let Some(range) = loc.elems.get(index).cloned() else {
            bail!(
                "sequence index {index} out of range ({} element(s))",
                loc.elems.len()
            );
        };
        let mut from = range.start;
        let mut with = String::new();
        if loc.elems.len() == 1 {
            // The last element goes: the key's value becomes `[]`.
            from = loc.key_value.start;
            if self.text[..from].ends_with(':') {
                with.push(' ');
            }
            with.push_str("[]");
            with.push_str(&self.text[from..range.start]);
        }
        self.replace(from..range.end, &with)
            .context("sequence removal produced malformed Unity YAML")
    }

    /// The number of elements in the block (or empty flow) sequence at `path`.
    pub fn sequence_len(&self, doc: usize, path: &[Seg]) -> Result<usize> {
        Ok(self.locate_sequence(doc, path)?.elems.len())
    }

    /// Byte ranges of the sequence's elements are private; this returns each element's text
    /// (the `- ` line and its continuation lines) so callers can find the one to remove.
    pub fn sequence_items(&self, doc: usize, path: &[Seg]) -> Result<Vec<String>> {
        let loc = self.locate_sequence(doc, path)?;
        Ok(loc
            .elems
            .iter()
            .map(|r| self.text[r.clone()].to_string())
            .collect())
    }

    /// Locate the block sequence introduced by the mapping key at `path`.
    fn locate_sequence(&self, doc: usize, path: &[Seg]) -> Result<SeqLoc> {
        let body = self.doc_body(doc)?;
        let lines = self.body_lines(&body);
        let key_value = self.resolve_path(&lines, path)?;
        let vtext = &self.text[key_value.clone()];
        if !(vtext.is_empty() || vtext == "[]") {
            bail!("path does not resolve to a block sequence (value is `{vtext}`)");
        }
        // The key line is the one containing the value range.
        let key_idx = lines
            .iter()
            .position(|l| {
                let start = l.content_start - l.indent;
                start <= key_value.start && key_value.start <= l.end
            })
            .context("could not locate the sequence key line")?;
        let key_line = lines[key_idx];
        let key_indent = key_line.indent;
        if vtext == "[]" {
            return Ok(SeqLoc {
                key_value,
                base: key_indent,
                elems: Vec::new(),
                block_end: key_line.next,
            });
        }
        // First non-blank line after the key decides the element indent (Unity: the key's own).
        let Some(first) = ((key_idx + 1)..lines.len()).find(|&j| lines[j].nonblank()) else {
            bail!("sequence key has no following lines");
        };
        let fl = lines[first];
        if fl.indent < key_indent || !self.text[fl.content_start..fl.end].starts_with('-') {
            bail!("sequence key is not followed by `- ` elements");
        }
        let base = fl.indent;
        let mut elems: Vec<Range<usize>> = Vec::new();
        let mut cur_start: Option<usize> = None;
        let mut block_end = fl.content_start - fl.indent;
        for lj in lines.iter().skip(first) {
            let line_start = lj.content_start - lj.indent;
            if !lj.nonblank() {
                continue;
            }
            let is_dash = self.text[lj.content_start..lj.end].starts_with('-');
            if lj.indent == base && is_dash {
                if let Some(s) = cur_start {
                    elems.push(s..line_start);
                }
                cur_start = Some(line_start);
                block_end = lj.next;
                continue;
            }
            if lj.indent > base {
                block_end = lj.next;
                continue;
            }
            // Same-or-shallower non-dash line: block over.
            break;
        }
        if let Some(s) = cur_start {
            elems.push(s..block_end);
        }
        Ok(SeqLoc {
            key_value,
            base,
            elems,
            block_end,
        })
    }

    // ---- internals ---------------------------------------------------------

    fn doc_body(&self, doc: usize) -> Result<Range<usize>> {
        self.docs.get(doc).map(|d| d.body.clone()).with_context(|| {
            format!(
                "document index {doc} out of range ({} docs)",
                self.docs.len()
            )
        })
    }

    /// Replace `range` with `with` — its line breaks converted to the file's own — then re-derive
    /// document spans. The result is validated first; if it does not parse, nothing changes.
    ///
    /// Documents parse independently of each other, so only the ones the edit touches are looked at
    /// again; a prefab rewrite makes hundreds of edits to a file of thousands of documents.
    fn replace(&mut self, range: Range<usize>, with: &str) -> Result<()> {
        let crlf = self
            .text
            .find('\n')
            .is_some_and(|i| self.text[..i].ends_with('\r'));
        let mut with = with.replace("\r\n", "\n");
        if crlf {
            with = with.replace('\n', "\r\n");
        }
        // The documents overlapping or adjoining the edit, and the text they span.
        let lo = self.docs.partition_point(|d| d.body.end < range.start);
        let hi = self.docs.partition_point(|d| d.header.start <= range.end);
        let start = match self.docs.get(lo) {
            Some(d) if lo < hi => d.header.start.min(range.start),
            _ => range.start,
        };
        let end = match hi.checked_sub(1).and_then(|last| self.docs.get(last)) {
            Some(d) if lo < hi => d.body.end.max(range.end),
            _ => range.end,
        };
        let edited = [
            &self.text[start..range.start],
            &with,
            &self.text[range.end..end],
        ]
        .concat();
        UnityFile::parse(&edited)?;
        let mut docs = Self::compute_docs(&edited);
        for d in &mut docs {
            d.shift(0, start);
        }
        for d in &mut self.docs[hi..] {
            d.shift(end, start + edited.len());
        }
        self.docs.splice(lo..hi, docs);
        self.text.replace_range(range, &with);
        Ok(())
    }

    /// Compute the document spans (identity + header/body byte ranges) for a Unity stream.
    fn compute_docs(text: &str) -> Vec<DocSpan> {
        let len = text.len();
        // Byte offset of the start of each physical line.
        let mut line_starts = vec![0usize];
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i + 1);
            }
        }
        // A trailing '\n' yields a phantom empty line at `len`; drop it.
        if line_starts.last() == Some(&len) && len > 0 {
            line_starts.pop();
        }

        let header_lines: Vec<usize> = line_starts
            .iter()
            .copied()
            .filter(|&s| text[s..].starts_with("---"))
            .collect();

        let mut docs = Vec::new();
        for (h, &header_start) in header_lines.iter().enumerate() {
            // Header line runs to the start of the next line (or EOF).
            let next = line_starts.partition_point(|&s| s <= header_start);
            let header_end = line_starts.get(next).copied().unwrap_or(len);
            let body_start = header_end;
            let body_end = header_lines.get(h + 1).copied().unwrap_or(len);

            let Some((class_id, file_id, stripped)) = parse_header(&text[header_start..header_end])
            else {
                continue;
            };
            let type_name = Self::first_body_key(text, body_start..body_end);
            docs.push(DocSpan {
                class_id,
                file_id,
                stripped,
                type_name,
                header: header_start..header_end,
                body: body_start..body_end,
            });
        }
        docs
    }

    /// The top-level type key of a body region (the text before the first `:` on the first
    /// non-blank line), or empty if there is none.
    fn first_body_key(text: &str, body: Range<usize>) -> String {
        for line in text[body].lines() {
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            return t.split(':').next().unwrap_or("").to_string();
        }
        String::new()
    }

    /// Build the line model for a body region.
    fn body_lines(&self, body: &Range<usize>) -> Vec<Line> {
        let mut out = Vec::new();
        let mut pos = body.start;
        while pos < body.end {
            let (end, next) = self.physical_line(pos, body.end);
            let line = &self.text[pos..end];
            let indent = line.len() - line.trim_start_matches(' ').len();
            let content_start = pos + indent;
            let (end, next) = self
                .wrapped_end(content_start, indent, end, next, body.end)
                .unwrap_or((end, next));
            out.push(Line {
                content_start,
                end,
                next,
                indent,
            });
            pos = next;
        }
        out
    }

    /// The end (before the line ending) of the physical line containing `pos`, and the start of the
    /// next one, bounded by `limit`.
    fn physical_line(&self, pos: usize, limit: usize) -> (usize, usize) {
        let rest = &self.text[pos..limit];
        match rest.find('\n') {
            Some(i) => (pos + rest[..i].trim_end_matches('\r').len(), pos + i + 1),
            None => (limit, limit),
        }
    }

    /// If the value on the line `content_start..end` continues on later physical lines — Unity
    /// wraps long inline maps and strings at 80 columns — the `(end, next)` of the last of them.
    fn wrapped_end(
        &self,
        content_start: usize,
        indent: usize,
        end: usize,
        next: usize,
        limit: usize,
    ) -> Option<(usize, usize)> {
        let content = &self.text[content_start..end];
        let dashes = dash_prefix(content);
        let item = content_start + dashes;
        // Where the value starts, and the column its continuation lines must be deeper than.
        let (value, parent) = match key_colon(&content[dashes..]) {
            Some(c) => (item + c + 1, indent + dashes),
            None if dashes > 0 => (item, indent + dashes - 1),
            None => (item, indent),
        };
        let value = end - self.text[value..end].trim_start_matches(' ').len();
        let last = match self.text.as_bytes()[value..end].first()? {
            b'{' | b'[' => value + scan_flow(&self.text[value..limit])?.1,
            b'\'' | b'"' => value + quoted_len(&self.text[value..limit])? - 1,
            b'-' if end - value == 1 => return None, // a bare `-`: a block follows, not a value
            _ => {
                // Plain (or `|`/`>`) text continues on every deeper line; blank ones may intervene.
                let (mut found, mut pos) = (None, next);
                while pos < limit {
                    let (e, n) = self.physical_line(pos, limit);
                    let line = &self.text[pos..e];
                    let text = line.trim_start_matches(' ');
                    if !text.is_empty() {
                        if line.len() - text.len() <= parent {
                            break;
                        }
                        found = Some((e, n));
                    }
                    pos = n;
                }
                return found;
            }
        };
        (last >= end).then(|| self.physical_line(last, limit))
    }

    /// The lines nested under the empty-valued key whose value would start at `value`, if any.
    fn nested_block(&self, lines: &[Line], value: usize) -> Option<Range<usize>> {
        let i = lines
            .iter()
            .position(|l| l.content_start <= value && value <= l.end)?;
        let key = lines[i];
        let column = key.indent + dash_prefix(&self.text[key.content_start..key.end]);
        let mut block: Option<Range<usize>> = None;
        for l in lines[i + 1..].iter().filter(|l| l.nonblank()) {
            let is_item = self.text[l.content_start..l.end].starts_with('-');
            if l.indent < column || (l.indent == column && !is_item) {
                break;
            }
            let start = l.content_start - l.indent;
            block = Some(block.map_or(start, |b| b.start)..l.next);
        }
        block
    }

    /// Resolve `path` to the byte range of the target value, starting from the fields of the body's
    /// single top-level `Type:` mapping.
    fn resolve_path(&self, lines: &[Line], path: &[Seg]) -> Result<Range<usize>> {
        if path.is_empty() {
            bail!("empty edit path");
        }
        let first = lines
            .iter()
            .position(|l| l.nonblank())
            .context("document body is empty")?;
        let type_indent = lines[first].indent;
        let lo = first + 1;
        let hi = lines.len();
        let base = lines[lo..hi]
            .iter()
            .find(|l| l.nonblank())
            .map(|l| l.indent)
            .filter(|&i| i > type_indent)
            .context("document body has no nested fields to edit")?;
        self.resolve_in(lines, lo, hi, base, path)
    }

    /// Resolve `path` within the block `lines[lo..hi]` whose direct members sit at indent `base`.
    fn resolve_in(
        &self,
        lines: &[Line],
        lo: usize,
        hi: usize,
        base: usize,
        path: &[Seg],
    ) -> Result<Range<usize>> {
        match &path[0] {
            Seg::Key(k) => {
                for i in lo..hi {
                    let l = lines[i];
                    if !l.nonblank() || l.indent != base {
                        continue;
                    }
                    // Unity writes a key's sequence value at the key's own indent, so `-` lines at
                    // `base` belong to a *previous* key's list — skip them and keep scanning for the
                    // next mapping key (e.g. `m_DefaultState` after an `m_ChildStates` list).
                    let content = &self.text[l.content_start..l.end];
                    if content.starts_with('-') {
                        continue;
                    }
                    if let Some((key, vr)) = self.parse_kv(l.content_start, l.end)
                        && key == k
                    {
                        return self.finish(vr, base, &path[1..], lines, i + 1, hi);
                    }
                }
                bail!("mapping key '{k}' not found");
            }
            Seg::Index(n) => {
                let mut count = 0;
                for i in lo..hi {
                    let l = lines[i];
                    if !l.nonblank() || l.indent != base {
                        continue;
                    }
                    let content = &self.text[l.content_start..l.end];
                    if !content.starts_with('-') {
                        // A non-`-` member at this indent ends the sequence (the block bound should
                        // already exclude it, but stop defensively rather than mis-count).
                        break;
                    }
                    if count == *n {
                        return self.resolve_seq_element(lines, i, hi, base, &path[1..]);
                    }
                    count += 1;
                }
                bail!("sequence index {n} out of range ({count} element(s) at this level)");
            }
        }
    }

    /// Resolve the remaining `rest` of a path within the sequence element that begins on line
    /// `elem` (a `- …` line at indent `base`).
    fn resolve_seq_element(
        &self,
        lines: &[Line],
        elem: usize,
        hi: usize,
        base: usize,
        rest: &[Seg],
    ) -> Result<Range<usize>> {
        let l = lines[elem];
        let content = &self.text[l.content_start..l.end];
        let after = if content.starts_with("- ") {
            2
        } else if content.starts_with('-') {
            1
        } else {
            0
        };
        let inline_start = l.content_start + after;
        // The element owns the following lines that are indented deeper than `base`.
        let mut child_hi = hi;
        for (j, lj) in lines.iter().enumerate().take(hi).skip(elem + 1) {
            if lj.nonblank() && lj.indent <= base {
                child_hi = j;
                break;
            }
        }

        let inline = &self.text[inline_start..l.end];

        // A flow-map element (`- {fileID: 110100000}`): the whole `{…}` is the element value. This
        // is how reference lists (transitions, child motions) are written.
        if inline.starts_with('{') {
            let vr = self.trim_value(inline_start, l.end);
            if rest.is_empty() {
                return Ok(vr);
            }
            return self.resolve_flow(vr, rest);
        }

        // A list whose elements are lists (`- - a`): the inline text is only its first element.
        if inline == "-" || inline.starts_with("- ") {
            bail!("sequence element is itself a list, which cannot be addressed by a path");
        }

        if rest.is_empty() {
            // Scalar element (`- VRCEmote`): the value is the inline text. A `key: value` element
            // with no field selector is ambiguous, so require one.
            if key_colon(inline).is_some() {
                bail!("sequence element is a mapping; append a field key to the path");
            }
            return Ok(self.trim_value(inline_start, l.end));
        }

        let field_indent = l.indent + 2; // column of the element's fields
        match &rest[0] {
            Seg::Key(k) => {
                // The first field is inline on the `- ` line (`- name: VRCEmote`).
                if let Some((ikey, ivr)) = self.parse_kv(inline_start, l.end)
                    && ikey == k
                {
                    return self.finish(ivr, field_indent, &rest[1..], lines, elem + 1, child_hi);
                }
                // Remaining fields are on following lines at `field_indent`.
                for j in (elem + 1)..child_hi {
                    let cl = lines[j];
                    if !cl.nonblank() || cl.indent != field_indent {
                        continue;
                    }
                    let cc = &self.text[cl.content_start..cl.end];
                    if cc.starts_with('-') {
                        continue;
                    }
                    if let Some((key, vr)) = self.parse_kv(cl.content_start, cl.end)
                        && key == k
                    {
                        return self.finish(vr, field_indent, &rest[1..], lines, j + 1, child_hi);
                    }
                }
                bail!("field '{k}' not found in sequence element");
            }
            Seg::Index(_) => {
                bail!("nested sequence indexing inside a sequence element is not supported")
            }
        }
    }

    /// Given a member's value range and remaining path, either return the value (path ends here),
    /// descend into an inline flow map, or descend into the member's nested block.
    fn finish(
        &self,
        value: Range<usize>,
        member_indent: usize,
        rest: &[Seg],
        lines: &[Line],
        child_lo: usize,
        child_hi: usize,
    ) -> Result<Range<usize>> {
        if rest.is_empty() {
            return Ok(value);
        }
        let valtext = &self.text[value.clone()];
        if valtext.starts_with('{') {
            return self.resolve_flow(value, rest);
        }
        if !valtext.is_empty() {
            bail!("path continues past a scalar value");
        }
        // Empty value: descend into the member's nested block. Two shapes are possible:
        //   - a nested *mapping*, whose keys are indented deeper than this member; or
        //   - a nested *sequence*, whose `- ` members Unity writes at this member's *own* indent.
        let Some(start) = (child_lo..child_hi).find(|&j| lines[j].nonblank()) else {
            bail!("no nested block to descend into");
        };
        let first = lines[start];
        let is_seq = first.indent == member_indent
            && self.text[first.content_start..first.end].starts_with('-');
        if !is_seq && first.indent <= member_indent {
            bail!("no nested block to descend into");
        }
        let base = first.indent;
        // The block ends at the first line that is neither deeper than the member nor a same-indent
        // sequence member of it.
        let mut endw = child_hi;
        for (j, lj) in lines.iter().enumerate().take(child_hi).skip(start) {
            if !lj.nonblank() {
                continue;
            }
            if lj.indent < member_indent {
                endw = j;
                break;
            }
            if lj.indent == member_indent && !self.text[lj.content_start..lj.end].starts_with('-') {
                endw = j;
                break;
            }
        }
        self.resolve_in(lines, start, endw, base, rest)
    }

    /// Resolve a single subfield key inside an inline flow map (`{fileID: N, guid: G, type: T}`).
    fn resolve_flow(&self, value: Range<usize>, rest: &[Seg]) -> Result<Range<usize>> {
        if rest.len() != 1 {
            bail!("descent into a flow map supports exactly one subfield key");
        }
        let Seg::Key(k) = &rest[0] else {
            bail!("a flow-map subfield must be a key, not an index");
        };
        let (commas, close) =
            scan_flow(&self.text[value.clone()]).context("flow map is not closed")?;
        let mut start = value.start + 1;
        for part_end in commas.into_iter().chain([close]) {
            let part_end = value.start + part_end;
            // A map wrapped onto a second line has its line break and indent before the key.
            let part = self.text[start..part_end].trim_start();
            if let Some((key, vr)) = self.parse_kv(part_end - part.len(), part_end)
                && key == k
            {
                return Ok(vr);
            }
            start = part_end + 1;
        }
        bail!("subfield '{k}' not found in flow map");
    }

    /// Parse a `key: value` line into `(key, value_range)`. The value range may be empty (a `key:`
    /// that introduces a nested block). Trailing spaces are excluded from the value range.
    fn parse_kv(&self, content_start: usize, end: usize) -> Option<(&str, Range<usize>)> {
        let content = &self.text[content_start..end];
        let colon = key_colon(content)?;
        let mut key = &content[..colon];
        if key.len() > 1 && quoted_len(key) == Some(key.len()) {
            key = &key[1..key.len() - 1];
        }
        let mut vs = content_start + colon + 1;
        if self.text[vs..end].starts_with(' ') {
            vs += 1;
        }
        Some((key, self.trim_value(vs, end)))
    }

    /// `start..end` with trailing spaces and line breaks trimmed.
    fn trim_value(&self, start: usize, end: usize) -> Range<usize> {
        start
            ..start
                + self.text[start..end]
                    .trim_end_matches([' ', '\r', '\n'])
                    .len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PARAMS: &str = "\
%YAML 1.1
%TAG !u! tag:unity3d.com,2011:
--- !u!114 &11400000
MonoBehaviour:
  m_ObjectHideFlags: 0
  m_Script: {fileID: 11500000, guid: abcdef0123456789abcdef0123456789, type: 3}
  m_Name: Parameters
  parameters:
  - name: VRCEmote
    valueType: 0
    saved: 1
    defaultValue: 0
  - name: Toggle1
    valueType: 2
    saved: 1
    defaultValue: 0
";

    // Two documents: a controller with an inline reference list and nested sequence elements.
    const CTRL: &str = "\
%YAML 1.1
%TAG !u! tag:unity3d.com,2011:
--- !u!1102 &110200002
AnimatorState:
  m_Name: Fist
  m_WriteDefaultValues: 0
  m_Motion: {fileID: 110600000}
  m_Transitions:
  - {fileID: 110100000}
--- !u!1107 &110700000
AnimatorStateMachine:
  m_ChildStates:
  - serializedVersion: 1
    m_State: {fileID: 110200001}
  m_DefaultState: {fileID: 0}
";

    fn edited(src: &str, f: impl FnOnce(&mut EditableUnityFile, usize)) -> String {
        let mut file = EditableUnityFile::parse(src).expect("parse");
        let doc = 0;
        f(&mut file, doc);
        file.into_string()
    }

    #[test]
    fn set_top_level_scalar_string_leaves_everything_else_byte_for_byte() {
        let out = edited(PARAMS, |f, d| {
            f.set_scalar(d, &parse_path("m_Name"), Scalar::Str("Renamed"))
                .unwrap();
        });
        assert!(out.contains("m_Name: Renamed\n"));
        // The reference, its guid, and every other line are untouched.
        assert!(out.contains(
            "m_Script: {fileID: 11500000, guid: abcdef0123456789abcdef0123456789, type: 3}"
        ));
        // Exactly one line differs from the original.
        let diffs = PARAMS
            .lines()
            .zip(out.lines())
            .filter(|(a, b)| a != b)
            .count();
        assert_eq!(diffs, 1, "only m_Name should change");
        assert_eq!(PARAMS.lines().count(), out.lines().count());
    }

    #[test]
    fn set_int_float_bool_scalars() {
        let out = edited(PARAMS, |f, d| {
            f.set_scalar(d, &parse_path("m_ObjectHideFlags"), Scalar::Int(1))
                .unwrap();
        });
        assert!(out.contains("m_ObjectHideFlags: 1\n"));

        // Float renders Unity-style: integral → bare, fractional → shortest.
        assert_eq!(Scalar::Float(0.0).render().unwrap(), "0");
        assert_eq!(Scalar::Float(0.25).render().unwrap(), "0.25");
        assert_eq!(Scalar::Bool(true).render().unwrap(), "1");
        assert_eq!(Scalar::Bool(false).render().unwrap(), "0");
    }

    #[test]
    fn edit_sequence_element_field_by_index() {
        // parameters/1/saved is the `saved:` of the SECOND element (Toggle1), not the first.
        let out = edited(PARAMS, |f, d| {
            f.set_scalar(d, &parse_path("parameters/1/saved"), Scalar::Int(0))
                .unwrap();
        });
        // First element's saved stays 1; second flips to 0.
        let toggle = out.split("- name: Toggle1").nth(1).unwrap();
        assert!(toggle.contains("saved: 0"));
        assert!(
            out.split("- name: VRCEmote")
                .nth(1)
                .unwrap()
                .contains("saved: 1")
        );
    }

    #[test]
    fn edit_inline_first_field_of_sequence_element() {
        // `name` is inline on the `- ` line itself.
        let out = edited(PARAMS, |f, d| {
            f.set_scalar(d, &parse_path("parameters/0/name"), Scalar::Str("Renamed"))
                .unwrap();
        });
        assert!(out.contains("- name: Renamed\n"));
        assert!(out.contains("- name: Toggle1\n"));
    }

    #[test]
    fn edit_flow_map_subfield_guid_and_fileid() {
        let out = edited(PARAMS, |f, d| {
            f.set_scalar(
                d,
                &parse_path("m_Script/guid"),
                Scalar::Str("00000000000000000000000000000000"),
            )
            .unwrap();
            f.set_scalar(d, &parse_path("m_Script/fileID"), Scalar::Int(99))
                .unwrap();
        });
        assert!(
            out.contains("m_Script: {fileID: 99, guid: 00000000000000000000000000000000, type: 3}")
        );
    }

    #[test]
    fn retarget_whole_reference() {
        // Re-point a local m_Motion at a clip in another asset.
        let out = edited(CTRL, |f, d| {
            f.set_reference(
                d,
                &parse_path("m_Motion"),
                7400000,
                Some("11111111111111111111111111111111"),
                2,
            )
            .unwrap();
        });
        assert!(out.contains(
            "m_Motion: {fileID: 7400000, guid: 11111111111111111111111111111111, type: 2}"
        ));
    }

    #[test]
    fn edit_flow_map_sequence_element() {
        // m_Transitions/0 is a bare `- {fileID: N}` reference element.
        let out = edited(CTRL, |f, d| {
            f.set_scalar(d, &parse_path("m_Transitions/0/fileID"), Scalar::Int(42))
                .unwrap();
        });
        assert!(out.contains("- {fileID: 42}\n"));
    }

    #[test]
    fn edit_nested_sequence_element_reference() {
        // m_ChildStates/0/m_State is a reference on a following line of the element (not inline).
        let file = EditableUnityFile::parse(CTRL).unwrap();
        let sm = file.doc_by_file_id(110700000).unwrap();
        let mut file = file;
        file.set_reference(sm, &parse_path("m_ChildStates/0/m_State"), 555, None, 0)
            .unwrap();
        assert!(file.text().contains("m_State: {fileID: 555}\n"));
    }

    #[test]
    fn doc_selection_by_file_id() {
        let file = EditableUnityFile::parse(CTRL).unwrap();
        assert_eq!(file.documents().len(), 2);
        assert_eq!(file.doc_by_file_id(110200002), Some(0));
        assert_eq!(file.doc_by_file_id(110700000), Some(1));
        assert_eq!(file.doc_by_file_id(999), None);
        assert_eq!(file.documents()[0].type_name, "AnimatorState");
    }

    #[test]
    fn errors_are_legible_not_panics() {
        let mut file = EditableUnityFile::parse(PARAMS).unwrap();
        // Missing key.
        let e = file
            .set_scalar(0, &parse_path("m_Nope"), Scalar::Int(1))
            .unwrap_err();
        assert!(e.to_string().contains("m_Nope"), "got: {e}");
        // Index out of range.
        let e = file
            .set_scalar(0, &parse_path("parameters/9/saved"), Scalar::Int(1))
            .unwrap_err();
        assert!(e.to_string().contains("out of range"), "got: {e}");
        // Scalar op on a reference.
        let e = file
            .set_scalar(0, &parse_path("m_Script"), Scalar::Int(1))
            .unwrap_err();
        assert!(e.to_string().contains("reference"), "got: {e}");
        // Doc index out of range.
        let e = file
            .set_scalar(7, &parse_path("m_Name"), Scalar::Int(1))
            .unwrap_err();
        assert!(e.to_string().contains("out of range"), "got: {e}");
    }

    #[test]
    fn crlf_line_endings_are_preserved() {
        let crlf = PARAMS.replace('\n', "\r\n");
        let mut file = EditableUnityFile::parse(&crlf).unwrap();
        file.set_scalar(0, &parse_path("m_Name"), Scalar::Str("X"))
            .unwrap();
        let out = file.into_string();
        assert!(
            out.contains("m_Name: X\r\n"),
            "CRLF preserved around the edit"
        );
        assert!(out.contains("type: 3}\r\n"));
    }

    #[test]
    fn parse_path_distinguishes_keys_and_indices() {
        assert_eq!(
            parse_path("parameters/0/defaultValue"),
            vec![
                Seg::Key("parameters".into()),
                Seg::Index(0),
                Seg::Key("defaultValue".into())
            ]
        );
        assert_eq!(parse_path("/m_Name/"), vec![Seg::Key("m_Name".into())]);
    }
}

#[cfg(test)]
mod structural_tests {
    use super::*;

    const PREFAB: &str = "\
%YAML 1.1
%TAG !u! tag:unity3d.com,2011:
--- !u!1 &100
GameObject:
  m_ObjectHideFlags: 0
  serializedVersion: 6
  m_Component:
  - component: {fileID: 400}
  - component: {fileID: 11400}
  - component: {fileID: 18300}
  m_Layer: 0
  m_Name: Root
--- !u!4 &400
Transform:
  m_GameObject: {fileID: 100}
  m_LocalRotation: {x: 0, y: 0, z: 0, w: 1}
  m_Children: []
  m_Father: {fileID: 0}
--- !u!114 &11400
MonoBehaviour:
  m_GameObject: {fileID: 100}
  m_Script: {fileID: 11500000, guid: aaaa0000aaaa0000aaaa0000aaaa0000, type: 3}
  m_Name:
  m_Damping: 0.2
--- !u!183 &18300
Cloth:
  m_GameObject: {fileID: 100}
  m_Enabled: 1
--- !u!1107 &1107000
AnimatorStateMachine:
  m_Name: SM
  m_ChildStates:
  - serializedVersion: 1
    m_State: {fileID: 1102001}
    m_Position: {x: 200, y: 0, z: 0}
  - serializedVersion: 1
    m_State: {fileID: 1102002}
    m_Position: {x: 200, y: 120, z: 0}
  m_DefaultState: {fileID: 1102001}
";

    fn file() -> EditableUnityFile {
        EditableUnityFile::parse(PREFAB).unwrap()
    }

    #[test]
    fn remove_document_drops_header_and_body_only() {
        let mut f = file();
        let cloth = f.doc_by_file_id(18300).unwrap();
        f.remove_document(cloth).unwrap();
        assert!(!f.text().contains("Cloth:"));
        assert!(!f.text().contains("&18300"));
        // Neighbours are byte-identical.
        assert!(
            f.text()
                .contains("  m_Damping: 0.2\n--- !u!1107 &1107000\n")
        );
        assert!(f.doc_by_file_id(18300).is_none());
        assert_eq!(f.documents().len(), 4);
    }

    #[test]
    fn replace_document_body_keeps_header_and_references() {
        let mut f = file();
        let mb = f.doc_by_file_id(11400).unwrap();
        f.replace_document_body(
            mb,
            "MonoBehaviour:\n  m_GameObject: {fileID: 100}\n  m_Script: {fileID: 1661641543, guid: 2a2c05204084d904aa4945ccff20d8e5, type: 3}\n  pull: 0.5",
        )
        .unwrap();
        assert!(f.text().contains("--- !u!114 &11400\nMonoBehaviour:\n  m_GameObject: {fileID: 100}\n  m_Script: {fileID: 1661641543"));
        assert!(!f.text().contains("m_Damping"));
        // The owning GameObject still lists it.
        assert!(f.text().contains("- component: {fileID: 11400}"));
        // Trailing newline was added; the next header is intact.
        assert!(f.text().contains("  pull: 0.5\n--- !u!183 &18300\n"));
    }

    #[test]
    fn retag_document_rewrites_header() {
        let mut f = file();
        let d = f.doc_by_file_id(18300).unwrap();
        f.retag_document(d, 114, 18300).unwrap();
        assert!(f.text().contains("--- !u!114 &18300\nCloth:"));
        assert_eq!(f.documents()[d].class_id, 114);
    }

    #[test]
    fn append_document_adds_at_end_and_rejects_duplicate_ids() {
        let mut f = file();
        let idx = f
            .append_document(
                114,
                999,
                "MonoBehaviour:\n  m_GameObject: {fileID: 100}\n  m_Name: New",
            )
            .unwrap();
        assert_eq!(idx, f.documents().len() - 1);
        assert!(f.text().ends_with(
            "--- !u!114 &999\nMonoBehaviour:\n  m_GameObject: {fileID: 100}\n  m_Name: New\n"
        ));
        assert!(
            f.append_document(114, 999, "MonoBehaviour:\n  m_Name: Dup")
                .is_err()
        );
    }

    #[test]
    fn append_sequence_item_converts_empty_flow_list_to_block() {
        let mut f = file();
        let tr = f.doc_by_file_id(400).unwrap();
        f.append_sequence_item(tr, &parse_path("m_Children"), "{fileID: 401}")
            .unwrap();
        assert!(
            f.text()
                .contains("  m_Children:\n  - {fileID: 401}\n  m_Father: {fileID: 0}\n")
        );
        assert_eq!(f.sequence_len(tr, &parse_path("m_Children")).unwrap(), 1);
        f.append_sequence_item(tr, &parse_path("m_Children"), "{fileID: 402}")
            .unwrap();
        assert!(
            f.text()
                .contains("  - {fileID: 401}\n  - {fileID: 402}\n  m_Father")
        );
    }

    #[test]
    fn append_sequence_item_multiline_element() {
        let mut f = file();
        let sm = f.doc_by_file_id(1107000).unwrap();
        f.append_sequence_item(
            sm,
            &parse_path("m_ChildStates"),
            "serializedVersion: 1\nm_State: {fileID: 1102003}\nm_Position: {x: 200, y: 240, z: 0}",
        )
        .unwrap();
        assert!(f.text().contains(
            "    m_Position: {x: 200, y: 120, z: 0}\n  - serializedVersion: 1\n    m_State: {fileID: 1102003}\n    m_Position: {x: 200, y: 240, z: 0}\n  m_DefaultState:"
        ));
        assert_eq!(f.sequence_len(sm, &parse_path("m_ChildStates")).unwrap(), 3);
    }

    #[test]
    fn remove_sequence_item_middle_and_last() {
        let mut f = file();
        let go = f.doc_by_file_id(100).unwrap();
        let p = parse_path("m_Component");
        let items = f.sequence_items(go, &p).unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[1], "  - component: {fileID: 11400}\n");
        f.remove_sequence_item(go, &p, 1).unwrap();
        assert!(f.text().contains("  m_Component:\n  - component: {fileID: 400}\n  - component: {fileID: 18300}\n  m_Layer: 0\n"));
        f.remove_sequence_item(go, &p, 1).unwrap();
        f.remove_sequence_item(go, &p, 0).unwrap();
        assert!(f.text().contains("  m_Component: []\n  m_Layer: 0\n"));
        assert_eq!(f.sequence_len(go, &p).unwrap(), 0);
        assert!(f.remove_sequence_item(go, &p, 0).is_err());
        // Round-trips back to block form.
        f.append_sequence_item(go, &p, "component: {fileID: 400}")
            .unwrap();
        assert!(
            f.text()
                .contains("  m_Component:\n  - component: {fileID: 400}\n  m_Layer: 0\n")
        );
    }

    #[test]
    fn remove_sequence_item_multiline_element() {
        let mut f = file();
        let sm = f.doc_by_file_id(1107000).unwrap();
        f.remove_sequence_item(sm, &parse_path("m_ChildStates"), 0)
            .unwrap();
        assert!(f.text().contains(
            "  m_ChildStates:\n  - serializedVersion: 1\n    m_State: {fileID: 1102002}\n    m_Position: {x: 200, y: 120, z: 0}\n  m_DefaultState:"
        ));
    }

    #[test]
    fn locate_sequence_rejects_scalars_and_flow_maps() {
        let f = file();
        let go = f.doc_by_file_id(100).unwrap();
        assert!(f.sequence_len(go, &parse_path("m_Name")).is_err());
        let tr = f.doc_by_file_id(400).unwrap();
        assert!(f.sequence_len(tr, &parse_path("m_Father")).is_err());
    }
}

/// Whether a flow map is an object reference (`{fileID: …}`) rather than, say, a vector.
fn is_reference(flow: &str) -> bool {
    flow.strip_prefix('{')
        .is_some_and(|inner| inner.trim_start().starts_with("fileID:"))
}

#[cfg(test)]
mod regression_tests {
    use super::*;

    const DOC: &str = "\
%YAML 1.1
%TAG !u! tag:unity3d.com,2011:
--- !u!114 &11400000
MonoBehaviour:
  m_Script: {fileID: 11500000, guid: abcdef0123456789abcdef0123456789,
    type: 3}
  m_Name: Parameters
  m_Note: a long description that Unity wrapped
    onto a second line
  m_Quoted: 'one, two
    three: four'
  m_Refs:
  - {fileID: 1, guid: abcdef0123456789abcdef0123456789,
    type: 2}
  - {fileID: 2}
  m_Empty:
  m_List: []
  m_Last: 1
";

    fn file() -> EditableUnityFile {
        EditableUnityFile::parse(DOC).unwrap()
    }

    #[test]
    fn an_edit_never_replaces_a_value_of_another_kind() {
        let text = DOC.replace(
            "  m_Last: 1\n",
            "  m_Vector: {x: 0, y: 1}\n  m_Nested:\n  - - a\n    - b\n  m_Last: 1\n",
        );
        let mut f = EditableUnityFile::parse(&text).unwrap();
        assert!(
            f.set_scalar(0, &parse_path("m_List"), Scalar::Bool(true))
                .is_err()
        );
        assert!(
            f.set_scalar(0, &parse_path("m_Nested/0"), Scalar::Str("w"))
                .is_err()
        );
        assert!(
            f.set_reference(0, &parse_path("m_Vector"), 5, None, 2)
                .is_err()
        );
        let injected = f.set_reference(0, &parse_path("m_Script"), 5, Some("xyz, a: b"), 2);
        assert!(injected.is_err());
        assert_eq!(f.text(), text);
        assert_eq!(
            f.get(0, &parse_path("m_Nested/0")).unwrap().raw.trim(),
            "- - a\n    - b"
        );
    }

    fn reparsed(f: &EditableUnityFile) -> crate::UnityDocument {
        UnityFile::parse(f.text()).unwrap().documents[0].clone()
    }

    /// Every `\n` is preceded by `\r`.
    fn all_crlf(s: &str) -> bool {
        s.matches('\n').count() == s.matches("\r\n").count()
    }

    #[test]
    fn strings_that_need_quoting_round_trip() {
        for s in [
            "Hat #1",
            "Hat: red",
            "@x",
            "'q",
            "\"dq\"",
            "it's",
            "trailing:",
            " padded ",
            "- dash",
            "{brace}",
            "[x]",
            "%x",
            "`x",
            "!x",
            "&x",
            "*x",
            "|x",
            ">x",
            ",x",
            "#x",
            "? x",
            "tab\tx",
            "back\\slash: x",
            "\u{30df}\u{30af}: \u{1f600} \u{e9}",
        ] {
            let mut f = file();
            f.set_scalar(0, &parse_path("m_Name"), Scalar::Str(s))
                .unwrap_or_else(|e| panic!("{s:?}: {e:#}"));
            assert_eq!(reparsed(&f).name(), Some(s), "{}", f.text());
            // The rest of the document is still addressable.
            f.set_scalar(0, &parse_path("m_Last"), Scalar::Int(2))
                .unwrap();
            assert!(f.text().ends_with("m_Last: 2\n"));
        }
    }

    #[test]
    fn strings_unity_writes_plain_stay_plain() {
        for s in [
            "Hat",
            "Armature/Head/Hat",
            "blendShape.Smile",
            "a, b",
            "a:b",
            "a#b",
            "-x",
            "007",
            "On",
            "0000000000000000e000000000000000",
            "",
        ] {
            assert_eq!(Scalar::Str(s).render().unwrap(), s);
        }
    }

    #[test]
    fn non_finite_floats_are_refused() {
        for v in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut f = file();
            assert!(
                f.set_scalar(0, &parse_path("m_Last"), Scalar::Float(v))
                    .is_err()
            );
            assert_eq!(f.text(), DOC, "a refused edit changes nothing");
        }
    }

    #[test]
    fn wrapped_flow_maps_are_editable() {
        let mut f = file();
        f.set_scalar(0, &parse_path("m_Script/type"), Scalar::Int(2))
            .unwrap();
        f.set_scalar(0, &parse_path("m_Script/guid"), Scalar::Str("ffff"))
            .unwrap();
        assert!(
            f.text()
                .contains("  m_Script: {fileID: 11500000, guid: ffff,\n    type: 2}\n  m_Name:")
        );
        f.set_reference(0, &parse_path("m_Script"), 5, None, 0)
            .unwrap();
        assert!(f.text().contains("  m_Script: {fileID: 5}\n  m_Name:"));

        // A wrapped element of a reference list, and the elements after it.
        let p = parse_path("m_Refs");
        assert_eq!(f.sequence_len(0, &p).unwrap(), 2);
        f.set_scalar(0, &parse_path("m_Refs/0/type"), Scalar::Int(3))
            .unwrap();
        assert!(f.text().contains(",\n    type: 3}\n  - {fileID: 2}\n"));
        f.remove_sequence_item(0, &p, 0).unwrap();
        assert!(f.text().contains("  m_Refs:\n  - {fileID: 2}\n"));
    }

    #[test]
    fn wrapped_scalars_are_replaced_whole() {
        let mut f = file();
        f.set_scalar(0, &parse_path("m_Note"), Scalar::Str("short"))
            .unwrap();
        f.set_scalar(0, &parse_path("m_Quoted"), Scalar::Str("q"))
            .unwrap();
        assert!(
            f.text()
                .contains("  m_Note: short\n  m_Quoted: q\n  m_Refs:\n")
        );
    }

    #[test]
    fn setting_an_empty_value_without_a_trailing_space_keeps_the_separator() {
        let mut f = file();
        f.set_scalar(0, &parse_path("m_Empty"), Scalar::Str("x"))
            .unwrap();
        assert!(f.text().contains("  m_Empty: x\n"));
    }

    #[test]
    fn structural_edits_keep_crlf() {
        let src = DOC.replace('\n', "\r\n");
        let mut f = EditableUnityFile::parse(&src).unwrap();
        f.append_document(114, 7, "MonoBehaviour:\n  m_Name: New\n  m_Other: 1")
            .unwrap();
        assert!(all_crlf(f.text()), "append_document: {:?}", f.text());
        f.append_sequence_item(0, &parse_path("m_List"), "a: 1\nb: 2")
            .unwrap();
        assert!(all_crlf(f.text()), "[] -> block: {:?}", f.text());
        f.append_sequence_item(0, &parse_path("m_List"), "a: 3\nb: 4")
            .unwrap();
        f.append_sequence_item(0, &parse_path("m_Refs"), "{fileID: 3}")
            .unwrap();
        assert!(all_crlf(f.text()), "append item: {:?}", f.text());
        assert!(f.text().contains(
            "  m_List:\r\n  - a: 1\r\n    b: 2\r\n  - a: 3\r\n    b: 4\r\n  m_Last: 1\r\n"
        ));
        f.remove_sequence_item(0, &parse_path("m_List"), 0).unwrap();
        f.remove_sequence_item(0, &parse_path("m_List"), 0).unwrap();
        assert!(f.text().contains("  m_List: []\r\n  m_Last: 1\r\n"));
        f.retag_document(1, 115, 8).unwrap();
        f.replace_document_body(1, "MonoBehaviour:\n  m_Name: Z")
            .unwrap();
        assert!(all_crlf(f.text()), "body/retag: {:?}", f.text());
        assert!(
            f.text()
                .ends_with("--- !u!115 &8\r\nMonoBehaviour:\r\n  m_Name: Z\r\n")
        );
    }

    #[test]
    fn structural_edits_do_not_bring_crlf_into_an_lf_file() {
        let mut f = file();
        f.append_document(114, 7, "MonoBehaviour:\r\n  m_Name: New\r\n")
            .unwrap();
        assert!(!f.text().contains('\r'));
    }

    #[test]
    fn get_reads_every_kind_of_value() {
        for src in [DOC.to_string(), DOC.replace('\n', "\r\n")] {
            let f = EditableUnityFile::parse(&src).unwrap();
            let get = |p: &str| f.get(0, &parse_path(p)).unwrap();
            let text = |p: &str| get(p).scalar().unwrap();
            assert_eq!(text("m_Name"), "Parameters");
            assert_eq!(text("m_Script/type"), "3");
            assert_eq!(
                text("m_Note"),
                "a long description that Unity wrapped onto a second line"
            );
            assert_eq!(text("m_Quoted"), "one, two three: four");
            assert_eq!(text("m_Empty"), "");
            assert_eq!(get("m_Script").kind, ValueKind::Reference);
            assert_eq!(get("m_Script").scalar(), None);
            assert_eq!(get("m_List").kind, ValueKind::Sequence);
            assert_eq!(get("m_Refs/1").raw, "{fileID: 2}");
            let refs = get("m_Refs");
            assert_eq!(refs.kind, ValueKind::Sequence);
            assert!(refs.raw.starts_with("  - {fileID: 1") && refs.raw.ends_with("{fileID: 2}"));
            assert_eq!(get("").kind, ValueKind::Mapping);
            assert!(get("").raw.starts_with("MonoBehaviour:"));
            assert!(f.get(0, &parse_path("m_Nope")).is_err());
            assert!(f.get(0, &parse_path("m_Refs/2")).is_err());
        }
    }

    #[test]
    fn get_reads_block_elements_and_nested_mappings() {
        let src = "--- !u!114 &1\nMonoBehaviour:\n  list:\n  - name: A\n    sub:\n      x: 1\n  - name: B\n  m_Last: 1\n";
        let f = EditableUnityFile::parse(src).unwrap();
        let get = |p: &str| f.get(0, &parse_path(p)).unwrap();
        assert_eq!(get("list/0").kind, ValueKind::Mapping);
        assert_eq!(get("list/0").raw, "  - name: A\n    sub:\n      x: 1");
        assert_eq!(get("list/0/sub").raw, "      x: 1");
        assert_eq!(get("list/0/sub").kind, ValueKind::Mapping);
        let mut f = f.clone();
        let e = f
            .set_scalar(0, &parse_path("list/0/sub"), Scalar::Int(1))
            .unwrap_err();
        assert!(e.to_string().contains("nested block"), "{e}");
    }

    /// Unity closes a string that ends in a line break with a quote at column 0.
    #[test]
    fn a_string_ending_in_a_line_break_is_read_and_edited() {
        let src = "--- !u!102 &5\nTextMesh:\n  m_Text: 'one\n\n    two\n\n'\n  m_List:\n  - t: \"a\\nb\n\n\"\n  m_Name: N\n";
        for src in [src.to_string(), src.replace('\n', "\r\n")] {
            let mut f = EditableUnityFile::parse(&src).unwrap();
            let get = |f: &EditableUnityFile, p: &str| f.get(0, &parse_path(p)).unwrap().scalar();
            assert_eq!(get(&f, "m_Text").as_deref(), Some("one\ntwo\n"));
            assert_eq!(get(&f, "m_List/0/t").as_deref(), Some("a\nb\n"));
            assert_eq!(
                reparsed(&f).body["m_Text"].as_str(),
                Some("one\ntwo\n"),
                "the reader agrees"
            );
            f.set_scalar(0, &parse_path("m_Name"), Scalar::Str("M"))
                .unwrap();
            assert_eq!(f.text(), src.replace("m_Name: N", "m_Name: M"));
            f.set_scalar(0, &parse_path("m_Text"), Scalar::Str("x"))
                .unwrap();
            assert!(f.text().contains("  m_Text: x"), "{}", f.text());
            assert_eq!(f.text().matches('\'').count(), 0);
        }
    }

    /// Edits only look again at the documents they touch; the spans must come out as if the whole
    /// file had been scanned.
    #[test]
    fn document_spans_stay_right_after_every_kind_of_edit() {
        let src = "%YAML 1.1\n--- !u!1 &1\nA:\n  l: []\n--- !u!4 &-2 stripped\n--- !u!4 &3\nB:\n  n: x\n--- !u!1 &4\nC:\n  n: y";
        let mut f = EditableUnityFile::parse(src).unwrap();
        type Edit = fn(&mut EditableUnityFile) -> Result<()>;
        let edits: [Edit; 9] = [
            |f| f.set_scalar(2, &parse_path("n"), Scalar::Str("longer")),
            |f| f.append_sequence_item(0, &parse_path("l"), "{fileID: 3}"),
            |f| f.append_document(1, 5, "D:\n  n: z").map(|_| ()),
            |f| f.retag_document(2, 114, 33),
            |f| f.replace_document_body(3, "C:\n  n: q\n  m: r"),
            |f| f.remove_document(1),
            |f| f.remove_document(0),
            |f| f.remove_document(2),
            |f| f.set_scalar(1, &parse_path("m"), Scalar::Str("s")),
        ];
        let spans = |docs: &[DocSpan]| -> Vec<_> {
            docs.iter()
                .map(|d| {
                    let ids = (d.class_id, d.file_id, d.stripped, d.type_name.clone());
                    (ids, d.header_range(), d.body_range())
                })
                .collect()
        };
        for (i, edit) in edits.iter().enumerate() {
            edit(&mut f).unwrap();
            let fresh = EditableUnityFile::parse(f.text()).unwrap();
            assert_eq!(
                spans(f.documents()),
                spans(fresh.documents()),
                "edit {i}\n{}",
                f.text()
            );
        }
        assert_eq!(f.documents().len(), 2);
        // A refused edit changes nothing.
        let before = f.text().to_string();
        assert!(f.replace_document_body(0, "B: [\n").is_err());
        assert_eq!(f.text(), before);
    }
}
