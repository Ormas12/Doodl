//! Undo/redo with memory-conscious tile-rect diffs.
//!
//! - Per-stroke commands store only the clamped bounding rect plus
//!   before/after pixels (typically kilobytes, not megabytes).
//! - Layer-structure operations (add/remove/reorder/meta/merge/flatten/...) store
//!   full layer snapshots; they are infrequent and correctness matters more
//!   than a few megabytes.
//! - The stack is bounded (default 50 entries) with byte accounting and
//!   eviction of the oldest entries first.

use uuid::Uuid;

use crate::common::{ForgeError, ForgeResult, IRect};
use crate::document::{Document, Layer};

const DEFAULT_LIMIT: usize = 50;
const MAX_BYTES: usize = 512 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct PixelDiff {
    pub layer_id: Uuid,
    pub rect: IRect,
    pub before: Vec<u8>,
    pub after: Vec<u8>,
}

#[derive(Debug, Clone)]
struct DocSnapshot {
    layers: Vec<Layer>,
    active: usize,
    width: u32,
    height: u32,
    struct_rev: u64,
}

impl DocSnapshot {
    fn capture(doc: &Document) -> Self {
        Self {
            layers: doc.layers.clone(),
            active: doc.active,
            width: doc.width,
            height: doc.height,
            struct_rev: doc.struct_rev,
        }
    }

    fn restore(&self, doc: &mut Document) {
        doc.layers = self.layers.clone();
        doc.active = self.active;
        doc.width = self.width;
        doc.height = self.height;
        doc.struct_rev = self.struct_rev;
        doc.mark_dirty();
    }

    fn bytes(&self) -> usize {
        self.layers
            .iter()
            .map(|l| l.pixels.len() + l.mask.as_ref().map_or(0, |m| m.len()))
            .sum::<usize>()
            + 1024
    }
}

#[derive(Debug, Clone)]
enum Cmd {
    Pixels {
        label: String,
        diff: PixelDiff,
    },
    Structure {
        label: String,
        before: DocSnapshot,
        after: DocSnapshot,
    },
    /// Mask-paint edit: one byte per pixel of `rect` for `layer_id`'s mask.
    Mask {
        label: String,
        layer_id: Uuid,
        rect: IRect,
        before: Vec<u8>,
        after: Vec<u8>,
    },
}

impl Cmd {
    fn bytes(&self) -> usize {
        match self {
            Self::Pixels { diff, .. } => diff.before.len() + diff.after.len() + 256,
            Self::Structure { before, after, .. } => before.bytes() + after.bytes() + 256,
            Self::Mask { before, after, .. } => before.len() + after.len() + 256,
        }
    }

    fn label(&self) -> &str {
        match self {
            Self::Pixels { label, .. } => label,
            Self::Structure { label, .. } => label,
            Self::Mask { label, .. } => label,
        }
    }
}

/// One entry on the undo or redo stack. `name` is a user-given checkpoint and
/// travels with the entry through undo/redo.
#[derive(Debug, Clone)]
struct Step {
    cmd: Cmd,
    name: Option<String>,
}

#[derive(Debug, Default)]
pub struct UndoStack {
    undo: Vec<Step>,
    redo: Vec<Step>,
    limit: usize,
    bytes: usize,
}

impl UndoStack {
    pub fn new() -> Self {
        Self {
            undo: vec![],
            redo: vec![],
            limit: DEFAULT_LIMIT,
            bytes: 0,
        }
    }

    pub fn with_limit(limit: usize) -> Self {
        Self {
            limit: limit.max(1),
            ..Self::new()
        }
    }

    pub fn set_limit(&mut self, limit: usize) {
        self.limit = limit.max(1);
        self.enforce();
    }

    pub fn len(&self) -> usize {
        self.undo.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    pub fn is_empty(&self) -> bool {
        self.undo.is_empty()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|s| s.cmd.label())
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|s| s.cmd.label())
    }

    /// Applied steps, oldest first: `(label, checkpoint name)`.
    pub fn undo_steps(&self) -> Vec<(&str, Option<&str>)> {
        self.undo
            .iter()
            .map(|s| (s.cmd.label(), s.name.as_deref()))
            .collect()
    }

    /// Undone steps in the order they would be redone: `(label, checkpoint name)`.
    pub fn redo_steps(&self) -> Vec<(&str, Option<&str>)> {
        self.redo
            .iter()
            .rev()
            .map(|s| (s.cmd.label(), s.name.as_deref()))
            .collect()
    }

    /// Name (`Some`) or un-name (`None`) the applied step at `index`, where 0 is
    /// the oldest. Returns false when no applied step has that index.
    pub fn set_step_name(&mut self, index: usize, name: Option<String>) -> bool {
        match self.undo.get_mut(index) {
            Some(step) => {
                step.name = name;
                true
            }
            None => false,
        }
    }

    pub fn memory_bytes(&self) -> usize {
        self.bytes
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.bytes = 0;
    }

    fn enforce(&mut self) {
        while self.undo.len() > self.limit || self.bytes > MAX_BYTES {
            if self.undo.is_empty() {
                break;
            }
            let oldest = self.undo.remove(0);
            self.bytes = self.bytes.saturating_sub(oldest.cmd.bytes());
        }
        // Redo history is dropped on new edits (see push), so no limit needed
        // beyond clearing; still cap it for safety.
        while self.redo.len() > self.limit {
            self.redo.remove(0);
        }
    }

    fn push_cmd(&mut self, cmd: Cmd) {
        self.bytes += cmd.bytes();
        self.undo.push(Step { cmd, name: None });
        self.redo.clear();
        self.enforce();
    }

    /// Record a stroke/pixel edit. `rect` must already be canvas-clamped.
    /// Returns true when an entry was recorded (false for empty/no-op edits).
    pub fn push_pixels(
        &mut self,
        label: impl Into<String>,
        layer_id: Uuid,
        rect: IRect,
        before: Vec<u8>,
        after: Vec<u8>,
    ) -> bool {
        if rect.is_empty() || before.is_empty() {
            return false;
        }
        if before == after {
            return false; // no-op strokes don't pollute history
        }
        self.push_cmd(Cmd::Pixels {
            label: label.into(),
            diff: PixelDiff {
                layer_id,
                rect,
                before,
                after,
            },
        });
        true
    }

    /// Record a mask-paint edit. `rect` must be canvas-clamped and `before`/`after`
    /// hold one byte per pixel of it.
    pub fn push_mask(
        &mut self,
        label: impl Into<String>,
        layer_id: Uuid,
        rect: IRect,
        before: Vec<u8>,
        after: Vec<u8>,
    ) -> bool {
        if rect.is_empty() || before.is_empty() || before == after {
            return false;
        }
        self.push_cmd(Cmd::Mask {
            label: label.into(),
            layer_id,
            rect,
            before,
            after,
        });
        true
    }

    /// Record a structural change. Caller applies the mutation between
    /// `capture_before` semantics: pass a closure? To keep call sites simple,
    /// we expose begin/end: snapshot before, mutate, then commit after.
    pub fn push_structure(
        &mut self,
        label: impl Into<String>,
        before: &Document,
        after: &Document,
    ) {
        // Skip if layers identical (cheap check on len + meta; pixels compared
        // only when lens match — still O(n) but rare).
        let b = DocSnapshot::capture(before);
        let a = DocSnapshot::capture(after);
        self.push_cmd(Cmd::Structure {
            label: label.into(),
            before: b,
            after: a,
        });
    }

    /// Convenience: snapshot `doc`, run `mutate`, record structure entry.
    pub fn transact(
        &mut self,
        label: impl Into<String>,
        doc: &mut Document,
        mutate: impl FnOnce(&mut Document) -> ForgeResult<()>,
    ) -> ForgeResult<()> {
        let before = doc.clone();
        mutate(doc)?;
        doc.check_invariants()?;
        let after = doc.clone();
        self.push_structure(label, &before, &after);
        Ok(())
    }

    pub fn undo(&mut self, doc: &mut Document) -> ForgeResult<String> {
        let Step { cmd, name } = self
            .undo
            .pop()
            .ok_or_else(|| ForgeError::History("Nothing to undo".into()))?;
        let label = cmd.label().to_string();
        match &cmd {
            Cmd::Pixels { diff, .. } => {
                let idx = doc
                    .find_layer(diff.layer_id)
                    .ok_or_else(|| ForgeError::History("Undo: layer no longer exists".into()))?;
                doc.put_rect(idx, &diff.rect, &diff.before)?;
            }
            Cmd::Structure { before, .. } => {
                before.restore(doc);
            }
            Cmd::Mask {
                layer_id,
                rect,
                before,
                ..
            } => {
                let idx = doc
                    .find_layer(*layer_id)
                    .ok_or_else(|| ForgeError::History("Undo: layer no longer exists".into()))?;
                doc.put_mask_rect(idx, rect, before)?;
            }
        }
        self.bytes = self.bytes.saturating_sub(cmd.bytes());
        // Move to redo (account bytes there? we track total of undo only for
        // eviction; redo entries are bounded by count. Keep it simple: add back
        // bytes so memory accounting stays conservative).
        self.bytes += cmd.bytes();
        self.redo.push(Step { cmd, name });
        // Recompute bytes conservatively to avoid drift.
        self.recompute_bytes();
        doc.mark_dirty();
        Ok(label)
    }

    pub fn redo(&mut self, doc: &mut Document) -> ForgeResult<String> {
        let Step { cmd, name } = self
            .redo
            .pop()
            .ok_or_else(|| ForgeError::History("Nothing to redo".into()))?;
        let label = cmd.label().to_string();
        match &cmd {
            Cmd::Pixels { diff, .. } => {
                let idx = doc
                    .find_layer(diff.layer_id)
                    .ok_or_else(|| ForgeError::History("Redo: layer no longer exists".into()))?;
                doc.put_rect(idx, &diff.rect, &diff.after)?;
            }
            Cmd::Structure { after, .. } => {
                after.restore(doc);
            }
            Cmd::Mask {
                layer_id,
                rect,
                after,
                ..
            } => {
                let idx = doc
                    .find_layer(*layer_id)
                    .ok_or_else(|| ForgeError::History("Redo: layer no longer exists".into()))?;
                doc.put_mask_rect(idx, rect, after)?;
            }
        }
        self.bytes = self.bytes.saturating_sub(cmd.bytes());
        self.bytes += cmd.bytes();
        self.undo.push(Step { cmd, name });
        self.recompute_bytes();
        doc.mark_dirty();
        Ok(label)
    }

    fn recompute_bytes(&mut self) {
        self.bytes = self.undo.iter().map(|s| s.cmd.bytes()).sum::<usize>()
            + self.redo.iter().map(|s| s.cmd.bytes()).sum::<usize>();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Document;

    fn red_doc() -> Document {
        let mut d = Document::new(16, 16).unwrap();
        d.fill_active_layer([255, 0, 0, 255]);
        d.mark_saved();
        d
    }

    #[test]
    fn checkpoint_name_survives_undo_redo() {
        let mut doc = red_doc();
        let mut hist = UndoStack::new();
        let rect = IRect::new(0, 0, 2, 2);
        let (_, before) = doc.get_rect(0, &rect).unwrap();
        doc.put_rect(0, &rect, &[0u8; 16]).unwrap();
        let (_, after) = doc.get_rect(0, &rect).unwrap();
        assert!(hist.push_pixels("Brush", doc.layers[0].id, rect, before, after));
        assert!(hist.set_step_name(0, Some("Sketch done".into())));
        assert!(!hist.set_step_name(5, Some("missing".into())));
        hist.undo(&mut doc).unwrap();
        assert_eq!(hist.redo_steps(), vec![("Brush", Some("Sketch done"))]);
        hist.redo(&mut doc).unwrap();
        assert_eq!(hist.undo_steps(), vec![("Brush", Some("Sketch done"))]);
        assert!(hist.set_step_name(0, None));
        assert_eq!(hist.undo_steps(), vec![("Brush", None)]);
    }

    #[test]
    fn mask_stroke_undo_redo_restores() {
        let mut doc = red_doc();
        doc.set_mask(0, vec![0u8; 16 * 16]).unwrap();
        let mut hist = UndoStack::new();
        let rect = IRect::new(2, 2, 4, 4);
        let before = doc.mask_rect(0, &rect).unwrap();
        let after = vec![255u8; 16];
        doc.put_mask_rect(0, &rect, &after).unwrap();
        assert!(hist.push_mask("Mask paint", doc.layers[0].id, rect, before.clone(), after.clone()));
        hist.undo(&mut doc).unwrap();
        assert_eq!(doc.mask_rect(0, &rect).unwrap(), before);
        hist.redo(&mut doc).unwrap();
        assert_eq!(doc.mask_rect(0, &rect).unwrap(), after);
        assert_eq!(doc.mask_rect(0, &IRect::new(0, 0, 1, 1)).unwrap(), vec![0u8]);
    }

    #[test]
    fn put_mask_rect_rejects_unclamped_rect() {
        let mut doc = red_doc();
        doc.set_mask(0, vec![0u8; 16 * 16]).unwrap();
        assert!(doc
            .put_mask_rect(0, &IRect::new(14, 14, 4, 4), &[255u8; 16])
            .is_err());
    }

    #[test]
    fn stroke_undo_redo_restores() {
        let mut doc = red_doc();
        let mut hist = UndoStack::new();
        let rect = IRect::new(0, 0, 4, 4);
        let (rc, before) = doc.get_rect(0, &rect).unwrap();
        // simulate paint: fill rect with blue
        let after = vec![0u8; 0].into_iter().collect::<Vec<u8>>();
        let _ = after;
        let mut after = before.clone();
        for px in after.chunks_mut(4) {
            px.copy_from_slice(&[0, 0, 255, 255]);
        }
        doc.put_rect(0, &rc, &after).unwrap();
        hist.push_pixels(
            "Stroke",
            doc.layers[0].id,
            rc,
            before.clone(),
            after.clone(),
        );
        assert!(hist.can_undo());
        hist.undo(&mut doc).unwrap();
        let (_, now) = doc.get_rect(0, &rect).unwrap();
        assert_eq!(now, before);
        hist.redo(&mut doc).unwrap();
        let (_, now2) = doc.get_rect(0, &rect).unwrap();
        assert_eq!(now2, after);
    }

    #[test]
    fn noop_push_ignored() {
        let mut hist = UndoStack::new();
        let doc = red_doc();
        let rect = IRect::new(0, 0, 2, 2);
        let (_, px) = doc.get_rect(0, &rect).unwrap();
        hist.push_pixels("x", doc.layers[0].id, rect, px.clone(), px);
        assert!(hist.is_empty());
    }

    #[test]
    fn structure_ordering() {
        let mut doc = red_doc();
        let mut hist = UndoStack::new();
        hist.transact("Add layer", &mut doc, |d| {
            d.add_layer(None);
            Ok(())
        })
        .unwrap();
        assert_eq!(doc.layers.len(), 2);
        hist.undo(&mut doc).unwrap();
        assert_eq!(doc.layers.len(), 1);
        hist.redo(&mut doc).unwrap();
        assert_eq!(doc.layers.len(), 2);
        assert_eq!(hist.undo_label(), Some("Add layer"));
    }

    #[test]
    fn limit_evicts_oldest() {
        let mut hist = UndoStack::with_limit(2);
        let mut doc = red_doc();
        for i in 0..4 {
            hist.transact(format!("op {i}"), &mut doc, |d| {
                d.add_layer(None);
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(hist.len(), 2);
    }

    #[test]
    fn redo_cleared_on_new_edit() {
        let mut doc = red_doc();
        let mut hist = UndoStack::new();
        hist.transact("a", &mut doc, |d| {
            d.add_layer(None);
            Ok(())
        })
        .unwrap();
        hist.undo(&mut doc).unwrap();
        assert!(hist.can_redo());
        hist.transact("b", &mut doc, |d| {
            d.add_layer(None);
            Ok(())
        })
        .unwrap();
        assert!(!hist.can_redo());
    }
}
