//! The review's shared display layout: the lines a text frontend shows,
//! in order, each with the gutter marker it earns.
//!
//! Plain text, markdown and the TUI all decorate this one walk, so they
//! agree on what a review looks like. Every line's text is the source
//! text of the line it came from: the declaration's own lines, the braces
//! the file writes, and a `…` where content was elided. Indentation is
//! the layout's, not the source's — the source's own leading whitespace
//! is dropped and its relative indentation kept under a cap, so deep
//! nesting cannot push a line past the pane.
//!
//! A composite is a block: its declaration opens it, its members sit
//! inside, and the source's closing line ends it. Blocks nest as far as
//! the source does — the items in a `mod` are blocks of their own, with
//! their fields or variants inside them. A member the source writes
//! elsewhere — a Rust `impl`, a Go method — is rendered under the header
//! or at the indentation its source actually gives it, never inside
//! braces it is not written in.

use crate::core::{ChangeSet, ItemStatus, ItemView};
use crate::item::Placement;

/// The marker a line carries in the gutter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Marker {
    Added,
    Removed,
    Modified,
    /// Unchanged context: a member shown whole inside a changed block.
    Unchanged,
    /// The base side of a modified item.
    Before,
    /// A blank separator.
    Blank,
}

/// One line of the review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Line<'a> {
    pub(crate) marker: Marker,
    /// Indentation in columns, before the text and after the gutter.
    pub(crate) indent: usize,
    /// The line's text, verbatim.
    pub(crate) text: &'a str,
    /// The item whose declaration this line shows, if it shows one.
    pub(crate) view: Option<&'a ItemView>,
    /// Whether this is the base side of a modified item.
    pub(crate) before: bool,
    /// Whether this is the first line of its side of the item.
    pub(crate) lead: bool,
}

/// The marker an item's own declaration lines carry.
const fn marker_of(status: &ItemStatus) -> Marker {
    match status {
        ItemStatus::Added => Marker::Added,
        ItemStatus::Removed => Marker::Removed,
        ItemStatus::Modified { .. } => Marker::Modified,
        ItemStatus::Unchanged => Marker::Unchanged,
    }
}

/// The marker the structural lines around an item carry: a block that
/// appeared or vanished is marked as such, everything else is context.
const fn structural(status: &ItemStatus) -> Marker {
    match status {
        ItemStatus::Added => Marker::Added,
        ItemStatus::Removed => Marker::Removed,
        ItemStatus::Modified { .. } | ItemStatus::Unchanged => Marker::Unchanged,
    }
}

/// The marker for the block a group of members sits in: the whole block
/// appeared, vanished, or merely holds a change.
fn group_marker<'a>(members: impl IntoIterator<Item = &'a ItemView>) -> Marker {
    let mut all_added = true;
    let mut all_removed = true;
    let mut any = false;
    for member in members {
        any = true;
        all_added &= member.status == ItemStatus::Added;
        all_removed &= member.status == ItemStatus::Removed;
    }
    if !any {
        Marker::Unchanged
    } else if all_added {
        Marker::Added
    } else if all_removed {
        Marker::Removed
    } else {
        Marker::Unchanged
    }
}

/// Where a block's header and its members sit.
const BLOCK: usize = 2;
/// One nesting level: a member inside its block.
const MEMBER: usize = 4;
/// Continuation lines never indent past this, however the source wraps.
const CONTINUATION_CAP: usize = 8;

/// Lays out one file's change set.
pub(crate) fn lines(changeset: &ChangeSet) -> Vec<Line<'_>> {
    let mut out = Vec::new();
    let mut prev_was_block = false;
    let mut i = 0;
    while i < changeset.blocks.len() {
        let block = &changeset.blocks[i];
        // A member whose parent is not in this file stands alone. Its
        // source block is still worth printing — but once, not once per
        // member — so consecutive rows sharing a header share it.
        if let Placement::Block(scope) = &block.item.placement
            && block.members.is_empty()
        {
            let start = i;
            while i < changeset.blocks.len()
                && changeset.blocks[i].members.is_empty()
                && changeset.blocks[i].item.placement == block.item.placement
            {
                i += 1;
            }
            let group: Vec<&ItemView> = changeset.blocks[start..i].iter().collect();
            paragraph(&mut out, prev_was_block);
            push_scope(&mut out, &scope.header, &scope.footer, &group, BLOCK);
            prev_was_block = true;
            continue;
        }
        let is_block = block.item.footer.is_some() || !block.members.is_empty();
        paragraph(&mut out, is_block || prev_was_block);
        push_block(&mut out, block, BLOCK);
        prev_was_block = is_block;
        i += 1;
    }
    out
}

/// A blank separator between paragraphs, unless there is nothing above.
fn paragraph(out: &mut Vec<Line<'_>>, blank: bool) {
    if blank && !out.is_empty() {
        out.push(Line {
            marker: Marker::Blank,
            indent: 0,
            text: "",
            view: None,
            before: false,
            lead: false,
        });
    }
}

/// One block: its declaration, its own members inside its braces —
/// recursively, so a module's items carry their fields or variants — then
/// whatever members the source writes elsewhere.
fn push_block<'a>(out: &mut Vec<Line<'a>>, view: &'a ItemView, indent: usize) {
    push_declaration(out, view, indent);
    for member in members_in(&view.members, &Placement::Body) {
        push_block(out, member, indent + MEMBER);
    }
    if let Some(footer) = &view.item.footer {
        if view.members.is_empty() {
            push_elision(out, indent + MEMBER);
        }
        push_structural(out, view, indent, footer);
    }
    for group in elsewhere(&view.members) {
        paragraph(out, true);
        match &group[0].item.placement {
            Placement::TopLevel => {
                for member in &group {
                    push_block(out, member, indent);
                }
            }
            Placement::Block(scope) => {
                push_scope(out, &scope.header, &scope.footer, &group, indent);
            }
            Placement::Body => {}
        }
    }
}

/// A block the source spells out around members, e.g. an `impl`.
fn push_scope<'a>(
    out: &mut Vec<Line<'a>>,
    header: &'a str,
    footer: &'a str,
    members: &[&'a ItemView],
    indent: usize,
) {
    let marker = group_marker(members.iter().copied());
    push_text(out, marker, indent, header, None, false);
    for member in members {
        push_block(out, member, indent + MEMBER);
    }
    out.extend(std::iter::once(Line {
        marker,
        indent,
        text: footer,
        view: None,
        before: false,
        lead: false,
    }));
}

/// An item's declaration lines, then its base side when it changed.
fn push_declaration<'a>(out: &mut Vec<Line<'a>>, view: &'a ItemView, indent: usize) {
    push_text(
        out,
        marker_of(&view.status),
        indent,
        &view.item.signature,
        Some(view),
        false,
    );
    if let ItemStatus::Modified { before } = &view.status {
        push_text(
            out,
            Marker::Before,
            indent,
            &before.signature,
            Some(view),
            true,
        );
    }
}

/// Pushes source text line by line: the first at `indent`, continuation
/// lines at `indent` plus their own relative indentation, capped.
fn push_text<'a>(
    out: &mut Vec<Line<'a>>,
    marker: Marker,
    indent: usize,
    text: &'a str,
    view: Option<&'a ItemView>,
    before: bool,
) {
    for (i, line) in text.split('\n').enumerate() {
        let (relative, body) = split_indent(line);
        out.push(Line {
            marker,
            indent: indent + if i == 0 { 0 } else { relative },
            text: body,
            view,
            before,
            lead: i == 0,
        });
    }
}

/// A line's leading whitespace, counted in columns under the cap, and
/// the line without it.
fn split_indent(line: &str) -> (usize, &str) {
    let mut width = 0;
    let mut at = 0;
    for c in line.chars() {
        match c {
            ' ' => width += 1,
            '\t' => width += 4,
            _ => break,
        }
        at += c.len_utf8();
    }
    (width.min(CONTINUATION_CAP), line[at..].trim_end())
}

/// The `…` row standing in for content the review elided. Dimmed
/// everywhere it is shown, so it never reads as source.
fn push_elision(out: &mut Vec<Line<'_>>, indent: usize) {
    out.push(Line {
        marker: Marker::Unchanged,
        indent,
        text: "…",
        view: None,
        before: false,
        lead: false,
    });
}

/// The line that closes a block, marked as the block is.
fn push_structural<'a>(out: &mut Vec<Line<'a>>, view: &ItemView, indent: usize, text: &'a str) {
    out.push(Line {
        marker: structural(&view.status),
        indent,
        text,
        view: None,
        before: false,
        lead: false,
    });
}

fn members_in<'a>(members: &'a [ItemView], placement: &Placement) -> Vec<&'a ItemView> {
    members
        .iter()
        .filter(|member| &member.item.placement == placement)
        .collect()
}

/// Members the source writes outside their parent's braces, grouped by
/// where it writes them: consecutive rows sharing a placement share a
/// block, and each run is returned in source order.
fn elsewhere(members: &[ItemView]) -> Vec<Vec<&ItemView>> {
    let mut groups: Vec<Vec<&ItemView>> = Vec::new();
    for member in members {
        if member.item.placement == Placement::Body {
            continue;
        }
        match groups.last_mut() {
            Some(group) if group[0].item.placement == member.item.placement => group.push(member),
            _ => groups.push(vec![member]),
        }
    }
    groups
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::core::ChangeSet;
    use crate::item::{Block, Item, ItemId, Kind, Line as SourceLine};

    fn item(name: &str, kind: Kind, signature: &str) -> Item {
        Item {
            id: ItemId {
                path: PathBuf::from("f.rs"),
                kind,
                name: name.into(),
            },
            signature: signature.into(),
            shape: signature.into(),
            line: SourceLine(1),
            parent: None,
            refs: Vec::new(),
            placement: Placement::TopLevel,
            footer: None,
        }
    }

    fn leaf(status: ItemStatus, item: Item) -> ItemView {
        ItemView {
            status,
            item,
            members: Vec::new(),
        }
    }

    fn rendered(blocks: Vec<ItemView>) -> Vec<(Marker, usize, String)> {
        lines(&ChangeSet { blocks })
            .into_iter()
            .map(|line| (line.marker, line.indent, line.text.to_owned()))
            .collect()
    }

    #[test]
    fn a_composite_opens_and_closes_with_the_lines_the_source_writes() {
        let mut view = leaf(
            ItemStatus::Unchanged,
            item("Item", Kind::Struct, "pub struct Item {"),
        );
        view.item.footer = Some("}".into());
        let mut member = item("Item::price", Kind::Field, "pub price: Money,");
        member.placement = Placement::Body;
        member.parent = Some("Item".into());
        view.members = vec![leaf(ItemStatus::Added, member)];
        assert_eq!(
            rendered(vec![view]),
            vec![
                (Marker::Unchanged, 2, "pub struct Item {".into()),
                (Marker::Added, 6, "pub price: Money,".into()),
                (Marker::Unchanged, 2, "}".into()),
            ]
        );
    }

    #[test]
    fn a_module_renders_its_items_inside_its_braces() {
        let mut module = leaf(
            ItemStatus::Unchanged,
            item("inner", Kind::Module, "mod inner {"),
        );
        module.item.footer = Some("}".into());

        let mut header = item("inner::S", Kind::Struct, "pub struct S {");
        header.footer = Some("}".into());
        header.placement = Placement::Body;
        header.parent = Some("inner".into());
        let mut field = item("inner::S::x", Kind::Field, "x: u8,");
        field.placement = Placement::Body;
        field.parent = Some("inner::S".into());
        let mut s = leaf(ItemStatus::Added, header);
        s.members = vec![leaf(ItemStatus::Unchanged, field)];
        module.members = vec![s];

        assert_eq!(
            rendered(vec![module]),
            vec![
                (Marker::Unchanged, 2, "mod inner {".into()),
                (Marker::Added, 6, "pub struct S {".into()),
                (Marker::Unchanged, 10, "x: u8,".into()),
                (Marker::Added, 6, "}".into()),
                (Marker::Unchanged, 2, "}".into()),
            ]
        );
    }

    #[test]
    fn an_elided_body_is_a_marker_under_the_declaration_then_the_closing_line() {
        let mut view = leaf(
            ItemStatus::Added,
            item(
                "put",
                Kind::Method,
                "fn put(&mut self, item: Item) -> Result<(), String> {",
            ),
        );
        view.item.footer = Some("}".into());
        assert_eq!(
            rendered(vec![view]),
            vec![
                (
                    Marker::Added,
                    2,
                    "fn put(&mut self, item: Item) -> Result<(), String> {".into()
                ),
                (Marker::Unchanged, 6, "…".into()),
                (Marker::Added, 2, "}".into()),
            ]
        );
    }

    #[test]
    fn a_modified_item_prints_its_base_side_beneath_it() {
        let before = item("get", Kind::Method, "fn get(&self) -> Option<Item>");
        let mut view = leaf(
            ItemStatus::Modified {
                before: Box::new(before),
            },
            item("get", Kind::Method, "fn get(&self) -> Option<&Item>"),
        );
        view.item.placement = Placement::Body;
        assert_eq!(
            rendered(vec![view]),
            vec![
                (Marker::Modified, 2, "fn get(&self) -> Option<&Item>".into()),
                (Marker::Before, 2, "fn get(&self) -> Option<Item>".into()),
            ]
        );
    }

    #[test]
    fn an_impl_member_prints_under_its_impl_header() {
        let scope = Block {
            header: "impl Store for MemoryStore {".into(),
            footer: "}".into(),
        };
        let mut field = item(
            "MemoryStore::items",
            Kind::Field,
            "items: HashMap<String, Item>,",
        );
        field.placement = Placement::Body;
        let mut block = leaf(
            ItemStatus::Unchanged,
            item("MemoryStore", Kind::Struct, "pub struct MemoryStore {"),
        );
        block.item.footer = Some("}".into());
        block.members.push(leaf(ItemStatus::Unchanged, field));
        let mut method = item("Method", Kind::Method, "fn get(&self) -> Option<&Item>");
        method.placement = Placement::Block(scope);
        block.members.push(leaf(
            ItemStatus::Modified {
                before: Box::new(method.clone()),
            },
            method,
        ));
        assert_eq!(
            rendered(vec![block]),
            vec![
                (Marker::Unchanged, 2, "pub struct MemoryStore {".into()),
                (Marker::Unchanged, 6, "items: HashMap<String, Item>,".into()),
                (Marker::Unchanged, 2, "}".into()),
                (Marker::Blank, 0, String::new()),
                (Marker::Unchanged, 2, "impl Store for MemoryStore {".into()),
                (Marker::Modified, 6, "fn get(&self) -> Option<&Item>".into()),
                (Marker::Before, 6, "fn get(&self) -> Option<&Item>".into()),
                (Marker::Unchanged, 2, "}".into()),
            ]
        );
    }

    #[test]
    fn a_go_method_prints_at_the_top_level_its_source_writes_it() {
        let mut block = leaf(
            ItemStatus::Unchanged,
            item("Client", Kind::Struct, "type Client struct {"),
        );
        block.item.footer = Some("}".into());
        let mut method = item(
            "Client.Close",
            Kind::Method,
            "func (c *Client) Close() error {",
        );
        method.placement = Placement::TopLevel;
        method.footer = Some("}".into());
        block.members.push(leaf(ItemStatus::Unchanged, method));
        assert_eq!(
            rendered(vec![block]),
            vec![
                (Marker::Unchanged, 2, "type Client struct {".into()),
                (Marker::Unchanged, 2, "}".into()),
                (Marker::Blank, 0, String::new()),
                (
                    Marker::Unchanged,
                    2,
                    "func (c *Client) Close() error {".into()
                ),
                (Marker::Unchanged, 6, "…".into()),
                (Marker::Unchanged, 2, "}".into()),
            ]
        );
    }

    #[test]
    fn a_wrapped_declaration_keeps_its_relative_indentation_under_the_cap() {
        let mut view = leaf(
            ItemStatus::Added,
            item(
                "put",
                Kind::Method,
                "fn put(\n        item: Item,\n                now: bool,\n) {",
            ),
        );
        view.item.footer = Some("}".into());
        assert_eq!(
            rendered(vec![view]),
            vec![
                (Marker::Added, 2, "fn put(".into()),
                (Marker::Added, 10, "item: Item,".into()),
                (Marker::Added, 10, "now: bool,".into()),
                (Marker::Added, 2, ") {".into()),
                (Marker::Unchanged, 6, "…".into()),
                (Marker::Added, 2, "}".into()),
            ]
        );
    }
}
