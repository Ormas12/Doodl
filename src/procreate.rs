//! Procreate `.brush` / `.brushset` settings reader.
//!
//! A Procreate brush is a zip containing the tip/grain PNGs plus a
//! `Brush.archive` Apple **binary property list** holding the paint
//! settings (a `SilicaBrush` object graph written by NSKeyedArchiver).
//! This module reads that archive and maps the settings it understands
//! onto our engine; anything it does not understand is reported back so
//! the caller can stay honest about what transferred.
//!
//! Everything is values-in-bytes driven and never trusts the file: every
//! read is bounds-checked and returns `None` on malformed input.

use std::collections::BTreeMap;

/// Settings read out of a `SilicaBrush`, all optional.
#[derive(Debug, Clone, Default)]
pub struct ProcreateSettings {
    pub spacing: Option<f32>,
    pub opacity: Option<f32>,
    pub size: Option<f32>,
    pub size_jitter: Option<f32>,
    pub opacity_jitter: Option<f32>,
    pub scatter: Option<f32>,
    pub smoothing: Option<f32>,
    pub pressure_size: Option<f32>,
    pub pressure_opacity: Option<f32>,
    /// Keys we saw but did not map (reported for honesty).
    pub unmapped: Vec<String>,
}

impl ProcreateSettings {
    /// Human summary of what was read, for the status bar.
    pub fn report(&self) -> String {
        let mut parts = Vec::new();
        let push = |name: &str, v: bool, parts: &mut Vec<String>| {
            if v {
                parts.push(name.to_string());
            }
        };
        push("spacing", self.spacing.is_some(), &mut parts);
        push("opacity", self.opacity.is_some(), &mut parts);
        push("size", self.size.is_some(), &mut parts);
        push("size jitter", self.size_jitter.is_some(), &mut parts);
        push("opacity jitter", self.opacity_jitter.is_some(), &mut parts);
        push("scatter", self.scatter.is_some(), &mut parts);
        push("smoothing", self.smoothing.is_some(), &mut parts);
        push("pressure→size", self.pressure_size.is_some(), &mut parts);
        push("pressure→opacity", self.pressure_opacity.is_some(), &mut parts);
        let mapped = if parts.is_empty() {
            "nothing".to_string()
        } else {
            parts.join(", ")
        };
        let extra = if self.unmapped.is_empty() {
            String::new()
        } else {
            format!("; {} other key(s) left alone", self.unmapped.len())
        };
        format!("settings mapped: {mapped}{extra}")
    }
}

/// One decoded bplist value (only the shapes we need).
#[derive(Debug, Clone)]
enum Pv {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Data(Vec<u8>),
    Str(String),
    Array(Vec<u64>),
    Dict(Vec<u64>),
}

/// A parsed binary property list: raw bytes + object offset table.
struct Bplist {
    data: Vec<u8>,
    /// Byte offset of object #i.
    offsets: Vec<usize>,
    obj_ref_size: usize,
}

impl Bplist {
    fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 40 || &bytes[..8] != b"bplist00" {
            return None;
        }
        let t = &bytes[bytes.len() - 32..];
        let offset_int_size = *t.get(6)? as usize;
        let obj_ref_size = *t.get(7)? as usize;
        if offset_int_size == 0 || offset_int_size > 8 || obj_ref_size == 0 || obj_ref_size > 8 {
            return None;
        }
        let num_objects = be_u64(&t[8..=15])? as usize;
        let top_object = be_u64(&t[16..=23])?;
        let table_off = be_u64(&t[24..=31])? as usize;
        let _ = top_object;
        if table_off.saturating_add(num_objects.saturating_mul(offset_int_size)) > bytes.len() {
            return None;
        }
        let mut offsets = Vec::with_capacity(num_objects);
        for i in 0..num_objects {
            let s = table_off + i * offset_int_size;
            let off = be_uint(&bytes[s..s + offset_int_size])? as usize;
            if off >= bytes.len() {
                return None;
            }
            offsets.push(off);
        }
        Some(Self {
            data: bytes.to_vec(),
            offsets,
            obj_ref_size,
        })
    }

    /// Object reference at index `i` as a raw u64 (0 = invalid).
    fn ref_at(&self, i: usize) -> Option<u64> {
        let off = *self.offsets.get(i)?;
        let b = be_uint(&self.data[off..off + self.obj_ref_size])?;
        Some(b as u64)
    }

    /// Decode object #i (following one level of references where needed).
    fn object(&self, i: usize) -> Option<Pv> {
        let off = *self.offsets.get(i)?;
        let mut pos = off;
        let marker = *self.data.get(pos)?;
        pos += 1;
        let ty = marker >> 4;
        let mut count = (marker & 0x0F) as usize;
        match ty {
            0x0 => match marker {
                0x00 | 0x08 => Some(Pv::Bool(false)),
                0x09 => Some(Pv::Bool(true)),
                0x0F => Some(Pv::Null),
                _ => Some(Pv::Null),
            },
            0x1 => {
                if count == 0x0F {
                    return None;
                }
                let n = 1usize << count;
                let b = self.data.get(pos..pos + n)?;
                Some(Pv::Int(be_int(b)))
            }
            0x2 => {
                let n = 1usize << count;
                let b = self.data.get(pos..pos + n)?;
                Some(Pv::Real(f64::from_be_bytes(b.try_into().ok()?)))
            }
            0x3 => {
                let b = self.data.get(pos..pos + 8)?;
                Some(Pv::Real(f64::from_be_bytes(b.try_into().ok()?)))
            }
            0x4 => {
                let len = self.length(&mut pos, count)?;
                let b = self.data.get(pos..pos + len)?;
                Some(Pv::Data(b.to_vec()))
            }
            0x5 => {
                let len = self.length(&mut pos, count)?;
                let b = self.data.get(pos..pos + len)?;
                Some(Pv::Str(String::from_utf8_lossy(b).to_string()))
            }
            0x6 => {
                let len = self.length(&mut pos, count)? * 2;
                let b = self.data.get(pos..pos + len)?;
                let u: Vec<u16> = b
                    .chunks_exact(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                Some(Pv::Str(String::from_utf16_lossy(&u)))
            }
            0x8 => {
                let n = (count + 1).min(16);
                let b = self.data.get(pos..pos + n)?;
                Some(Pv::Int(be_int(b)))
            }
            0xA => {
                if count == 0x0F {
                    let len = self.length(&mut pos, 0x0F)?;
                    count = len;
                }
                let mut out = Vec::with_capacity(count);
                for k in 0..count {
                    let s = pos + k * self.obj_ref_size;
                    let b = self.data.get(s..s + self.obj_ref_size)?;
                    out.push(be_uint(b)?);
                }
                Some(Pv::Array(out))
            }
            0xD => {
                if count == 0x0F {
                    let len = self.length(&mut pos, 0x0F)?;
                    count = len;
                }
                let mut out = Vec::with_capacity(count * 2);
                for k in 0..(count * 2) {
                    let s = pos + k * self.obj_ref_size;
                    let b = self.data.get(s..s + self.obj_ref_size)?;
                    out.push(be_uint(b)?);
                }
                Some(Pv::Dict(out))
            }
            _ => None,
        }
    }

    /// bplist "length" handling: if the low nibble was 0xF, read a following
    /// int object to get the real length.
    fn length(&self, pos: &mut usize, count: usize) -> Option<usize> {
        if count != 0x0F {
            return Some(count);
        }
        let marker = *self.data.get(*pos)?;
        *pos += 1;
        if marker >> 4 != 0x1 {
            return None;
        }
        let n = 1usize << (marker & 0x0F);
        let b = self.data.get(*pos..*pos + n)?;
        *pos += n;
        Some(be_uint(b)? as usize)
    }
}

fn be_uint(b: &[u8]) -> Option<u64> {
    let mut v: u64 = 0;
    for &c in b {
        v = (v << 8) | c as u64;
    }
    if b.is_empty() {
        None
    } else {
        Some(v)
    }
}

/// Signed read used by the int branch (two's-complement, big-endian).
fn be_int(b: &[u8]) -> i64 {
    if b.is_empty() {
        return 0;
    }
    let mut v: i64 = if b[0] & 0x80 != 0 { -1 } else { 0 };
    for &c in b {
        v = (v << 8) | c as i64;
    }
    v
}

fn be_u64(b: &[u8]) -> Option<u64> {
    if b.len() != 8 {
        return None;
    }
    let mut a = [0u8; 8];
    a.copy_from_slice(b);
    Some(u64::from_be_bytes(a))
}

/// Pull the `$classname` out of a class-desc object (for logging).
fn class_name(b: &Bplist, idx: u64) -> Option<String> {
    let obj = b.object(idx as usize)?;
    if let Pv::Dict(pairs) = obj {
        let n = pairs.len() / 2;
        for i in 0..n {
            let k = b.object(pairs[i] as usize)?;
            let v = b.ref_at(pairs[n + i] as usize)?;
            if let Pv::Str(s) = k {
                if s == "$classname" {
                    if let Some(Pv::Str(n)) = b.object(v as usize) {
                        return Some(n);
                    }
                }
            }
        }
    }
    None
}

/// Resolve the archive's root object, unwrapping the NSKeyedArchiver
/// envelope (`$top` -> `root`) when present.
fn root_object(b: &Bplist) -> Option<u64> {
    let top = be_u64(&b.data[b.data.len() - 32 + 16..b.data.len() - 32 + 24])?;
    let obj = b.object(top as usize)?;
    let Pv::Dict(pairs) = obj else {
        // Some writers point $top straight at the payload.
        return Some(top);
    };
    for i in 0..pairs.len() / 2 {
        let k = b.object(pairs[i * 2] as usize)?;
        let vi = pairs[i * 2 + 1];
        if let Pv::Str(s) = k {
            if s == "$top" {
                if let Some(Pv::Dict(inner)) = b.object(vi as usize) {
                    if let Some(first) = inner.first() {
                        return Some(*first);
                    }
                }
            }
            // Some archives embed the brush under "$objects".
            if s == "$objects" {
                if let Some(Pv::Array(items)) = b.object(vi as usize) {
                    // The SilicaBrush is the first dict-with-class entry.
                    for idx in items {
                        if let Some(name) = class_name(b, idx) {
                            if name.contains("Silica") {
                                return Some(idx);
                            }
                        }
                    }
                }
            }
        }
    }
    Some(top)
}

/// Read the brush's key/value map (keys are strings, values are scalars).
fn brush_map(b: &Bplist) -> BTreeMap<String, Option<f32>> {
    let mut out = BTreeMap::new();
    let Some(root) = root_object(b) else {
        return out;
    };
    let Some(Pv::Dict(pairs)) = b.object(root as usize) else {
        return out;
    };
    // A binary plist dict stores all key refs first, then all value refs.
    let n = pairs.len() / 2;
    for i in 0..n {
        let ki = pairs[i];
        let vi = pairs[n + i];
        let Some(Pv::Str(key)) = b.object(ki as usize) else {
            continue;
        };
        if key.starts_with('$') {
            continue;
        }
        // Follow the reference to the value object.
        let val = match b.object(vi as usize) {
            Some(Pv::Real(f)) => Some(f as f32),
            Some(Pv::Int(n)) => Some(n as f32),
            Some(Pv::Bool(x)) => Some(if x { 1.0 } else { 0.0 }),
            _ => None,
        };
        out.insert(key, val);
    }
    out
}

/// Field aliases for each setting we understand.
const SPACING: &[&str] = &["spacing", "brushSpacing"];
const OPACITY: &[&str] = &["opacity", "flow"];
const SIZE: &[&str] = &["size"];
const SIZE_JITTER: &[&str] = &["sizeJitter"];
const OPACITY_JITTER: &[&str] = &["opacityJitter"];
const SCATTER: &[&str] = &["scatter"];
const SMOOTHING: &[&str] = &["smoothing"];
const PRESSURE_SIZE: &[&str] = &["pressureSize"];
const PRESSURE_OPACITY: &[&str] = &["pressureOpacity"];

fn pick(map: &BTreeMap<String, Option<f32>>, names: &[&str]) -> Option<f32> {
    for n in names {
        if let Some(Some(v)) = map.get(*n) {
            return Some(*v);
        }
    }
    None
}

/// Parse the bplist settings out of a Procreate archive's bytes.
pub fn parse_settings(archive: &[u8]) -> ProcreateSettings {
    let mut s = ProcreateSettings::default();
    let Some(bp) = Bplist::parse(archive) else {
        return s;
    };
    let map = brush_map(&bp);
    s.spacing = pick(&map, SPACING);
    s.opacity = pick(&map, OPACITY);
    s.size = pick(&map, SIZE);
    s.size_jitter = pick(&map, SIZE_JITTER);
    s.opacity_jitter = pick(&map, OPACITY_JITTER);
    s.scatter = pick(&map, SCATTER);
    s.smoothing = pick(&map, SMOOTHING);
    s.pressure_size = pick(&map, PRESSURE_SIZE);
    s.pressure_opacity = pick(&map, PRESSURE_OPACITY);
    // Everything with a readable value that we did not map.
    for (k, v) in &map {
        if v.is_none() {
            continue;
        }
        let known = SPACING.contains(&k.as_str())
            || OPACITY.contains(&k.as_str())
            || SIZE.contains(&k.as_str())
            || SIZE_JITTER.contains(&k.as_str())
            || OPACITY_JITTER.contains(&k.as_str())
            || SCATTER.contains(&k.as_str())
            || SMOOTHING.contains(&k.as_str())
            || PRESSURE_SIZE.contains(&k.as_str())
            || PRESSURE_OPACITY.contains(&k.as_str());
        if !known {
            s.unmapped.push(k.clone());
        }
    }
    s.unmapped.sort();
    s
}

#[cfg(test)]
pub(crate) mod testutil {
    /// Build a minimal bplist holding a flat brush dictionary (no
    /// NSKeyedArchiver envelope), for use by cross-module tests.
    pub(crate) fn silica_bplist(pairs: &[(&str, f64)]) -> Vec<u8> {
        struct B {
            objects: Vec<Vec<u8>>,
        }
        impl B {
            fn new() -> Self {
                Self { objects: vec![] }
            }
            fn push(&mut self, b: Vec<u8>) -> u64 {
                self.objects.push(b);
                (self.objects.len() - 1) as u64
            }
            fn ascii(&mut self, s: &str) -> u64 {
                let mut v = vec![0x50 | s.len() as u8];
                v.extend_from_slice(s.as_bytes());
                self.push(v)
            }
            fn real(&mut self, f: f64) -> u64 {
                let mut v = vec![0x23];
                v.extend_from_slice(&f.to_be_bytes());
                self.push(v)
            }
            fn dict(&mut self, ks: &[u64], vs: &[u64]) -> u64 {
                let mut v = vec![0xD0 | ks.len() as u8];
                v.extend(ks.iter().map(|k| *k as u8));
                v.extend(vs.iter().map(|k| *k as u8));
                self.push(v)
            }
            fn finish(self, top: u64) -> Vec<u8> {
                let n = self.objects.len();
                let table_off = 8;
                let mut out = b"bplist00".to_vec();
                let mut offset = table_off + n;
                let mut table = Vec::new();
                for o in &self.objects {
                    table.push(offset as u8);
                    offset += o.len();
                }
                out.extend_from_slice(&table);
                for o in &self.objects {
                    out.extend_from_slice(o);
                }
                let mut t = [0u8; 32];
                t[6] = 1;
                t[7] = 1;
                t[8..=15].copy_from_slice(&(n as u64).to_be_bytes());
                t[16..=23].copy_from_slice(&top.to_be_bytes());
                t[24..=31].copy_from_slice(&(table_off as u64).to_be_bytes());
                out.extend_from_slice(&t);
                out
            }
        }
        let mut b = B::new();
        let mut ks = Vec::new();
        let mut vs = Vec::new();
        for (k, v) in pairs {
            ks.push(b.ascii(k));
            vs.push(b.real(*v));
        }
        let top = b.dict(&ks, &vs);
        b.finish(top)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::testutil::silica_bplist;

    #[test]
    fn reads_silica_settings_from_bplist() {
        let bytes = silica_bplist(&[
            ("spacing", 0.25),
            ("opacity", 0.8),
            ("size", 0.42),
            ("smoothing", 0.3),
            ("pressureSize", 1.0),
            ("wetBleed", 0.05),
        ]);
        let s = parse_settings(&bytes);
        assert!((s.spacing.unwrap() - 0.25).abs() < 1e-6, "spacing");
        assert!((s.opacity.unwrap() - 0.8).abs() < 1e-6, "opacity");
        assert!((s.size.unwrap() - 0.42).abs() < 1e-6, "size");
        assert!((s.smoothing.unwrap() - 0.3).abs() < 1e-6, "smoothing");
        assert!((s.pressure_size.unwrap() - 1.0).abs() < 1e-6, "pressure");
        assert_eq!(s.unmapped, vec!["wetBleed".to_string()], "unmapped listed");
        assert!(s.report().contains("spacing"));
        assert!(s.report().contains("1 other key"));
    }

    #[test]
    fn garbage_input_yields_defaults() {
        assert!(parse_settings(b"not a bplist at all").spacing.is_none());
        assert!(parse_settings(b"bplist00\x00\x00").spacing.is_none());
    }
}
