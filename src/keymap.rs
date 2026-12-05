//! Rebindable keyboard shortcuts. Bindings are stored in settings as egui key
//! names plus modifier flags, so they survive restarts and stay editable by hand.

use eframe::egui::{InputState, Key, Modifiers};
use serde::{Deserialize, Serialize};

/// Everything a key can trigger. Escape, Enter, Delete and Backspace are
/// handled directly and cannot be rebound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) enum Action {
    Brush,
    Pencil,
    Eraser,
    Eyedropper,
    Hand,
    Fill,
    Line,
    Gradient,
    MagicWand,
    Smudge,
    Liquify,
    Text,
    Rectangle,
    Ellipse,
    RectSelect,
    Move,
    Crop,
    SwapColors,
    BrushSmaller,
    BrushLarger,
    Undo,
    Redo,
    Save,
    SaveAs,
    Open,
    New,
    SelectAll,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Copy,
    Cut,
    Paste,
}

impl Action {
    pub(crate) const ALL: &'static [Action] = &[
        Action::Brush,
        Action::Pencil,
        Action::Eraser,
        Action::Eyedropper,
        Action::Hand,
        Action::Fill,
        Action::Line,
        Action::Gradient,
        Action::MagicWand,
        Action::Smudge,
        Action::Liquify,
        Action::Text,
        Action::Rectangle,
        Action::Ellipse,
        Action::RectSelect,
        Action::Move,
        Action::Crop,
        Action::SwapColors,
        Action::BrushSmaller,
        Action::BrushLarger,
        Action::Undo,
        Action::Redo,
        Action::Save,
        Action::SaveAs,
        Action::Open,
        Action::New,
        Action::SelectAll,
        Action::ZoomIn,
        Action::ZoomOut,
        Action::ZoomReset,
        Action::Copy,
        Action::Cut,
        Action::Paste,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Action::Brush => "Brush",
            Action::Pencil => "Pencil",
            Action::Eraser => "Eraser",
            Action::Eyedropper => "Eyedropper",
            Action::Hand => "Hand",
            Action::Fill => "Fill",
            Action::Line => "Line",
            Action::Gradient => "Gradient",
            Action::MagicWand => "Magic wand",
            Action::Smudge => "Smudge",
            Action::Liquify => "Liquify",
            Action::Text => "Text",
            Action::Rectangle => "Rectangle",
            Action::Ellipse => "Ellipse",
            Action::RectSelect => "Rectangle select",
            Action::Move => "Move",
            Action::Crop => "Crop",
            Action::SwapColors => "Swap foreground / background",
            Action::BrushSmaller => "Brush size down",
            Action::BrushLarger => "Brush size up",
            Action::Undo => "Undo",
            Action::Redo => "Redo",
            Action::Save => "Save",
            Action::SaveAs => "Save as",
            Action::Open => "Open",
            Action::New => "New document",
            Action::SelectAll => "Select all",
            Action::ZoomIn => "Zoom in",
            Action::ZoomOut => "Zoom out",
            Action::ZoomReset => "Zoom to 100%",
            Action::Copy => "Copy selection",
            Action::Cut => "Cut selection",
            Action::Paste => "Paste",
        }
    }

    pub(crate) fn default_binding(self) -> Option<Binding> {
        let plain = |k: Key| Some(Binding::new(k, false, false));
        let ctrl = |k: Key| Some(Binding::new(k, true, false));
        let ctrl_shift = |k: Key| Some(Binding::new(k, true, true));
        match self {
            Action::Brush => plain(Key::B),
            Action::Pencil => plain(Key::P),
            Action::Eraser => plain(Key::E),
            Action::Eyedropper => plain(Key::I),
            Action::Hand => plain(Key::H),
            Action::Fill => plain(Key::G),
            Action::Line => plain(Key::L),
            Action::Gradient => plain(Key::D),
            Action::MagicWand => plain(Key::W),
            Action::Smudge => plain(Key::F),
            Action::Liquify => plain(Key::Q),
            Action::Text => plain(Key::T),
            Action::Rectangle => plain(Key::U),
            Action::Ellipse => plain(Key::O),
            Action::RectSelect => plain(Key::M),
            Action::Move => plain(Key::V),
            Action::Crop => plain(Key::C),
            Action::SwapColors => plain(Key::X),
            Action::BrushSmaller => plain(Key::OpenBracket),
            Action::BrushLarger => plain(Key::CloseBracket),
            Action::Undo => ctrl(Key::Z),
            Action::Redo => ctrl_shift(Key::Z),
            Action::Save => ctrl(Key::S),
            Action::SaveAs => ctrl_shift(Key::S),
            Action::Open => ctrl(Key::O),
            Action::New => ctrl(Key::N),
            Action::SelectAll => ctrl(Key::A),
            Action::ZoomIn => ctrl(Key::Equals),
            Action::ZoomOut => ctrl(Key::Minus),
            Action::ZoomReset => ctrl(Key::Num0),
            Action::Copy => ctrl(Key::C),
            Action::Cut => ctrl(Key::X),
            Action::Paste => ctrl(Key::V),
        }
    }
}

/// One key plus modifiers. The key is stored by egui name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Binding {
    pub(crate) key: String,
    #[serde(default)]
    pub(crate) ctrl: bool,
    #[serde(default)]
    pub(crate) shift: bool,
}

impl Binding {
    pub(crate) fn new(key: Key, ctrl: bool, shift: bool) -> Self {
        Self {
            key: key.name().to_string(),
            ctrl,
            shift,
        }
    }

    /// Builds a binding from a captured key press.
    pub(crate) fn from_press(key: Key, modifiers: Modifiers) -> Self {
        Self::new(key, modifiers.command, modifiers.shift)
    }

    pub(crate) fn key(&self) -> Option<Key> {
        Key::from_name(&self.key)
    }

    /// True on the frame the bound key goes down with exactly these modifiers.
    pub(crate) fn pressed(&self, i: &InputState) -> bool {
        self.key().is_some_and(|k| i.key_pressed(k))
            && i.modifiers.command == self.ctrl
            && i.modifiers.shift == self.shift
    }

    /// Human-readable form such as "Ctrl+Shift+S".
    pub(crate) fn label(&self) -> String {
        let mut out = String::new();
        if self.ctrl {
            out.push_str("Ctrl+");
        }
        if self.shift {
            out.push_str("Shift+");
        }
        let key = match self.key.as_str() {
            "OpenBracket" => "[",
            "CloseBracket" => "]",
            "Equals" => "=",
            "Minus" => "-",
            other => other,
        };
        out.push_str(key);
        out
    }
}

/// Keys that cannot be bound because the canvas handles them directly.
pub(crate) fn is_reserved(key: Key) -> bool {
    matches!(
        key,
        Key::Escape | Key::Enter | Key::Delete | Key::Backspace | Key::Tab
    )
}

/// User overrides on top of the default bindings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Keymap {
    /// `None` means the action is unbound.
    overrides: Vec<(Action, Option<Binding>)>,
}

impl Keymap {
    pub(crate) fn binding(&self, action: Action) -> Option<Binding> {
        match self.overrides.iter().find(|(a, _)| *a == action) {
            Some((_, b)) => b.clone(),
            None => action.default_binding(),
        }
    }

    pub(crate) fn is_default(&self, action: Action) -> bool {
        !self.overrides.iter().any(|(a, _)| *a == action)
    }

    /// Binds `action` to `binding`. Any other action already using that key
    /// is unbound so one key never triggers two actions.
    pub(crate) fn set(&mut self, action: Action, binding: Option<Binding>) {
        if let Some(new) = &binding {
            for other in Action::ALL.iter().copied() {
                if other != action && self.binding(other).as_ref() == Some(new) {
                    self.put(other, None);
                }
            }
        }
        self.put(action, binding);
    }

    pub(crate) fn reset_one(&mut self, action: Action) {
        self.overrides.retain(|(a, _)| *a != action);
    }

    pub(crate) fn reset_all(&mut self) {
        self.overrides.clear();
    }

    fn put(&mut self, action: Action, binding: Option<Binding>) {
        match self.overrides.iter_mut().find(|(a, _)| *a == action) {
            Some(entry) => entry.1 = binding,
            None => self.overrides.push((action, binding)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_bindings_are_unique() {
        let mut seen: Vec<Binding> = Vec::new();
        for a in Action::ALL.iter().copied() {
            if let Some(b) = a.default_binding() {
                assert!(!seen.contains(&b), "duplicate default for {}", a.label());
                seen.push(b);
            }
        }
    }

    #[test]
    fn default_keys_resolve_by_name() {
        for a in Action::ALL.iter().copied() {
            let b = a.default_binding().expect("every action has a default");
            assert!(b.key().is_some(), "key name {:?} does not resolve", b.key);
        }
    }

    #[test]
    fn binding_round_trips_through_json() {
        let mut km = Keymap::default();
        km.set(Action::Eraser, Some(Binding::new(Key::Q, true, true)));
        let json = serde_json::to_string(&km).unwrap();
        let back: Keymap = serde_json::from_str(&json).unwrap();
        assert_eq!(back, km);
        assert_eq!(
            back.binding(Action::Eraser),
            Some(Binding::new(Key::Q, true, true))
        );
    }

    #[test]
    fn setting_a_used_key_unbinds_the_other_action() {
        let mut km = Keymap::default();
        let b_key = Binding::new(Key::B, false, false);
        km.set(Action::Eyedropper, Some(b_key.clone()));
        assert_eq!(km.binding(Action::Eyedropper), Some(b_key.clone()));
        assert_eq!(km.binding(Action::Brush), None);
    }

    #[test]
    fn reset_one_restores_default() {
        let mut km = Keymap::default();
        km.set(Action::Brush, None);
        assert_eq!(km.binding(Action::Brush), None);
        km.reset_one(Action::Brush);
        assert_eq!(km.binding(Action::Brush), Action::Brush.default_binding());
        assert!(km.is_default(Action::Brush));
    }

    #[test]
    fn label_shows_modifiers() {
        assert_eq!(Binding::new(Key::S, true, true).label(), "Ctrl+Shift+S");
        assert_eq!(Binding::new(Key::OpenBracket, false, false).label(), "[");
    }
}
