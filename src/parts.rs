//! Small builders for the primitive nodes the new-connection card is drawn with.

use portix_extension::ui::{Node, Pick, Style, TextSize, Token};

pub fn boxed(style: Style, children: Vec<Node>) -> Node {
    Node::Box { style, children, click: None, value: String::new(), copy: None, tip: None, keys: vec![], pick: None }
}

pub fn label(text: impl Into<String>, style: Style) -> Node {
    Node::Label { text: text.into(), style, marks: vec![] }
}

/// Small grey text, for what a part is for.
pub fn muted(text: impl Into<String>) -> Node {
    label(text, Style { text_color: Some(Token::Muted), text_size: Some(TextSize::Xs), ..Default::default() })
}

/// A part's name above it, as a form field's label.
pub fn heading(text: impl Into<String>) -> Node {
    label(text, Style { text_color: Some(Token::Muted), text_size: Some(TextSize::Sm), ..Default::default() })
}

/// What a box does when clicked; a box that is not one is left as it is.
pub trait BoxExt {
    fn clicked(self, event: &str, value: &str) -> Node;
    fn tipped(self, tip: &str) -> Node;
    /// The click opens the file dialog first and carries the chosen path.
    fn picking(self) -> Node;
}

impl BoxExt for Node {
    fn clicked(mut self, event: &str, val: &str) -> Node {
        if let Node::Box { click, value, .. } = &mut self {
            *click = Some(event.into());
            *value = val.into();
        }
        self
    }

    fn tipped(mut self, text: &str) -> Node {
        if let Node::Box { tip, .. } = &mut self {
            *tip = Some(text.into());
        }
        self
    }

    fn picking(mut self) -> Node {
        if let Node::Box { pick, .. } = &mut self {
            *pick = Some(Pick::Path);
        }
        self
    }
}
