//! Pure diff between two Surfaces, grouped the way a reviewer reads.
//!
//! Matching is by `ItemId`: same id and same `shape` → unchanged, same
//! id with a different shape → modified, id in head but not base →
//! added, id in base but not head → removed. Comparing shape rather than
//! `signature` keeps a body edit from reading as a structural change,
//! even where the body shares the declaration's line.
//!
//! Items are then grouped into *blocks*: an item plus all of its
//! members, which nest as deep as the source does — a module's items,
//! and their fields or variants under those. A block whose composite
//! changed anywhere carries **all** of its members — unchanged ones as
//! context — so a frontend can show the entire enum/struct/interface
//! with the changes in place, not orphaned member rows.
//!
//! Output order is deterministic: head order drives the blocks (and the
//! members within them), removed members trail their block, and removed
//! top-level items trail the file. A removed composite keeps its
//! members — the mirror of an added composite. Blocks with no change
//! anywhere — at any depth — are dropped. No IO, no language knowledge —
//! this layer never imports tree-sitter.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::item::{Definition, Item, Line};
use crate::surface::Surface;

/// How one item moved between the two Surfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ItemStatus {
    Added,
    Removed,
    Modified {
        /// The base side, boxed: an `Item` is three strings and a
        /// vector, and only a modified row carries a second one.
        before: Box<Item>,
    },
    /// Identical on both sides — carried so composites render whole.
    Unchanged,
}

impl ItemStatus {
    pub(crate) const fn is_changed(&self) -> bool {
        !matches!(self, Self::Unchanged)
    }

    /// The status as a lowercase word, for serialized output.
    pub(crate) const fn as_str(&self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Removed => "removed",
            Self::Modified { .. } => "modified",
            Self::Unchanged => "unchanged",
        }
    }
}

/// One rendered block: an item and its members (members never nest
/// further today).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ItemView {
    pub(crate) status: ItemStatus,
    pub(crate) item: Item,
    pub(crate) members: Vec<Self>,
}

impl ItemView {
    const fn leaf(status: ItemStatus, item: Item) -> Self {
        Self {
            status,
            item,
            members: Vec::new(),
        }
    }

    pub(crate) fn is_changed(&self) -> bool {
        self.status.is_changed() || self.members.iter().any(Self::is_changed)
    }
}

/// The diff of two Surfaces.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ChangeSet {
    pub(crate) blocks: Vec<ItemView>,
}

impl ChangeSet {
    pub(crate) const fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }
}

/// One file's contribution to a review: it was deleted outright, its
/// shape changed in a way worth showing, or a producer could not parse it
/// at one side of the range. A deleted file carries its base surface
/// diffed against nothing, so every item it held is removed. Built by the
/// composition root and consumed by frontends — the multi-file aggregate
/// that pairs a `ChangeSet` with the path it came from. Files whose API
/// shape did not move are dropped before this stage, so every
/// `FileChange` renders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileChange {
    pub(crate) path: PathBuf,
    pub(crate) kind: FileChangeKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FileChangeKind {
    Deleted(ChangeSet),
    Changed(ChangeSet),
    /// A producer could not parse the file, so its API surface is unknown:
    /// neither "changed" nor "untouched" would be honest.
    Unparseable,
}

/// How much of a change the review covers: changed files whose two sides
/// parsed and diffed, changed files skipped because no producer supports
/// them, changed files a producer could not parse, and — among the
/// analyzed ones — changed files whose only structural change was test
/// code, left out by `--no-tests`. Lets an empty review tell "nothing to
/// analyze" from "surface untouched", keeps a parse failure out of both,
/// and says when the change was tests rather than vouch for a surface it
/// never showed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Coverage {
    pub(crate) analyzed: usize,
    pub(crate) skipped: usize,
    pub(crate) unparseable: usize,
    /// Test-only files among `analyzed`.
    pub(crate) tests: usize,
}

/// A review's fidelity: how its Surfaces were produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tier {
    /// Tree-sitter extraction; type references are displayed, not resolved.
    Syntactic,
    /// Every type reference the review carries resolved to a definition,
    /// through the language's own tooling. Claimed only when that is
    /// true of the whole review, both sides included.
    Semantic,
}

impl Tier {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Syntactic => "syntactic",
            Self::Semantic => "semantic",
        }
    }
}

/// What a review's resolution achieved, for the frontends that report
/// it: how many `TypeRef` edges the review holds (both sides), how many
/// of them carry a definition, and — when the tier is syntactic — why.
/// `resolved < refs` is the honest account of a weaker tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Resolution {
    pub(crate) refs: usize,
    pub(crate) resolved: usize,
    pub(crate) reason: Option<&'static str>,
}

/// A resolved type reference: the definition chosen, and how contested
/// its name is. `candidates` of one means the name is unambiguous;
/// anything higher means resolution had to guess and frontends should
/// say so.
#[derive(Debug)]
pub(crate) struct Resolved<'a> {
    pub(crate) def: &'a ItemView,
    pub(crate) candidates: usize,
}

/// A head-wide index of item definitions, for resolving `TypeRef`s.
///
/// Two tiers live here. The name tier is exact match (with a fallback to
/// the final segment of a qualified name, `pkg.Client` → `Client`) and is
/// what a reference without a resolved definition falls back to. The
/// resolved tier keys by declaration *site* — the path and line a
/// `Definition` names — so an edge a language server resolved lands on the
/// item it actually points at, however contested its name is.
///
/// Members attach to their parent's entry across files, so an `impl` in
/// another file lands on the type it extends. Every definition of a
/// colliding name is kept; the name tier prefers one in the referencing
/// item's own file, then falls back to the first seen.
#[derive(Debug, Default)]
pub(crate) struct TypeIndex {
    by_name: HashMap<String, Vec<ItemView>>,
    /// Declaration site → the names declared there, so a resolved
    /// `Definition` can find the item — and with it, the members the name
    /// tier attached — back.
    by_site: HashMap<PathBuf, HashMap<Line, Vec<String>>>,
    /// The inverse edge: type name → every item whose signature
    /// references it. Keyed by the final segment of the reference as
    /// written, matching how `lookup` normalizes.
    users: HashMap<String, Vec<ItemView>>,
    /// The resolved inverse: the site a reference resolved to → every item
    /// whose signature references it. Exact where `users` is a guess.
    users_at: HashMap<PathBuf, HashMap<Line, Vec<ItemView>>>,
}

impl TypeIndex {
    pub(crate) fn build(surfaces: &[Surface]) -> Self {
        let mut by_name: HashMap<String, Vec<ItemView>> = HashMap::new();
        let mut by_site: HashMap<PathBuf, HashMap<Line, Vec<String>>> = HashMap::new();
        for surface in surfaces {
            for item in surface.iter().filter(|i| i.parent.is_none()) {
                by_name
                    .entry(item.id.name.clone())
                    .or_default()
                    .push(ItemView::leaf(ItemStatus::Unchanged, item.clone()));
                by_site
                    .entry(item.id.path.clone())
                    .or_default()
                    .entry(item.line)
                    .or_default()
                    .push(item.id.name.clone());
            }
        }
        for surface in surfaces {
            for item in surface.iter() {
                let Some(parent) = &item.parent else {
                    continue;
                };
                let Some(defs) = by_name.get_mut(parent) else {
                    continue;
                };
                // A member joins the definition in its own file when one
                // exists — an impl block next to its type — and the
                // first definition otherwise.
                let at = defs
                    .iter()
                    .position(|d| d.item.id.path == item.id.path)
                    .unwrap_or(0);
                defs[at]
                    .members
                    .push(ItemView::leaf(ItemStatus::Unchanged, item.clone()));
            }
        }
        let mut users: HashMap<String, Vec<ItemView>> = HashMap::new();
        let mut users_at: HashMap<PathBuf, HashMap<Line, Vec<ItemView>>> = HashMap::new();
        for surface in surfaces {
            for item in surface.iter() {
                let view = || ItemView::leaf(ItemStatus::Unchanged, item.clone());
                for reference in &item.refs {
                    let name = final_segment(&reference.name);
                    users.entry(name.to_owned()).or_default().push(view());
                    if let Some(definition) = &reference.definition {
                        users_at
                            .entry(definition.path.clone())
                            .or_default()
                            .entry(definition.line)
                            .or_default()
                            .push(view());
                    }
                }
            }
        }
        Self {
            by_name,
            by_site,
            users,
            users_at,
        }
    }

    /// The item a resolved `Definition` names, when the index carries it:
    /// a definition outside the indexed tree — the standard library, a
    /// dependency — has none, and the frontend says where it lives
    /// instead of pretending to know its shape. `name` is the reference as
    /// written, which picks the right name when a site declares several.
    pub(crate) fn at(&self, definition: &Definition, name: &str) -> Option<&ItemView> {
        let wanted = final_segment(name);
        let declared = self
            .by_site
            .get(&definition.path)
            .and_then(|lines| lines.get(&definition.line))
            .and_then(|names| {
                names
                    .iter()
                    .find(|declared| final_segment(declared) == wanted)
                    .or_else(|| names.first())
            })
            .map_or(wanted, String::as_str);
        let defs = self.by_name.get(declared)?;
        let in_file: Vec<&ItemView> = defs
            .iter()
            .filter(|def| def.item.id.path == definition.path)
            .collect();
        in_file
            .iter()
            .find(|def| def.item.line == definition.line)
            .or_else(|| {
                if in_file.len() == 1 {
                    in_file.first()
                } else {
                    None
                }
            })
            .copied()
    }

    /// Every item whose signature resolves to the definition at
    /// `path:line` — the exact inverse of a resolved edge.
    pub(crate) fn resolving_to(&self, path: &Path, line: Line) -> &[ItemView] {
        self.users_at
            .get(path)
            .and_then(|lines| lines.get(&line))
            .map_or(&[], Vec::as_slice)
    }

    /// Every item whose signature references `name` — the reverse of
    /// `lookup`. Name-based, like everything at this tier: two types
    /// sharing a name share a user list.
    pub(crate) fn users_of(&self, name: &str) -> &[ItemView] {
        self.users.get(name).map_or(&[], Vec::as_slice)
    }

    /// Resolves `name` as seen from `from` (the referencing item's
    /// file): a definition in the same file wins over one elsewhere.
    pub(crate) fn lookup(&self, name: &str, from: &Path) -> Option<Resolved<'_>> {
        let defs = self.candidates(name)?;
        let def = defs
            .iter()
            .find(|d| d.item.id.path == from)
            .unwrap_or(defs.first()?);
        Some(Resolved {
            def,
            candidates: defs.len(),
        })
    }

    fn candidates(&self, name: &str) -> Option<&Vec<ItemView>> {
        self.by_name.get(name).or_else(|| {
            let last = final_segment(name);
            (last != name).then(|| self.by_name.get(last))?
        })
    }
}

/// `pkg.Client` → `Client`, `Foo::Bar` → `Bar`; a bare name unchanged.
/// Shared with the TUI, which matches an item's declared name against the
/// names its rows reference the same way the index does.
pub(crate) fn final_segment(name: &str) -> &str {
    name.rsplit(['.', ':']).next().unwrap_or(name)
}

/// The block whose item is named `name`, searching the members of each
/// block as well: a module's items are its members, and a struct's fields
/// are members of the struct, so a parent can sit at any depth the source
/// nests to. First match in render order wins.
fn block_named<'a>(blocks: &'a mut [ItemView], name: &str) -> Option<&'a mut ItemView> {
    for block in blocks.iter_mut() {
        if block.item.id.name == name {
            return Some(block);
        }
        if let Some(found) = block_named(&mut block.members, name) {
            return Some(found);
        }
    }
    None
}

pub(crate) fn diff(base: &Surface, head: &Surface) -> ChangeSet {
    let base_by_id = base.by_id();
    let head_by_id = head.by_id();

    let status_of = |item: &Item| match base_by_id.get(&item.id) {
        None => ItemStatus::Added,
        Some(prev) if prev.shape != item.shape => ItemStatus::Modified {
            before: Box::new((*prev).clone()),
        },
        Some(_) => ItemStatus::Unchanged,
    };

    // Pass 1: a block per head item, members attached to the block whose
    // name their `parent` names. A member whose parent isn't in the file
    // (an impl for a type declared elsewhere, or a member seen before its
    // parent) degrades to its own block.
    let mut blocks: Vec<ItemView> = Vec::new();
    for item in head.iter() {
        let attached = item
            .parent
            .as_deref()
            .and_then(|parent| block_named(&mut blocks, parent));
        match attached {
            Some(block) => block
                .members
                .push(ItemView::leaf(status_of(item), item.clone())),
            None => blocks.push(ItemView::leaf(status_of(item), item.clone())),
        }
    }

    // Pass 2: removed items from base. A removed composite keeps its
    // members, however deep, so a deleted type or module shows what went
    // with it. Removed top-level items trail the file in base order; a
    // removed member of a composite that survived attaches to its head
    // block, and one with no block anywhere stands on its own.
    let survivors = blocks.len();
    for item in base.iter() {
        if item.parent.is_none() && !head_by_id.contains_key(&item.id) {
            blocks.push(ItemView::leaf(ItemStatus::Removed, item.clone()));
        }
    }
    for item in base.iter() {
        let Some(parent) = item.parent.as_deref() else {
            continue;
        };
        if head_by_id.contains_key(&item.id) {
            continue;
        }
        let view = ItemView::leaf(ItemStatus::Removed, item.clone());
        // A removal row outranks a head block of the same name: the
        // member went with the composite that vanished, not with
        // whatever since took its name.
        if let Some(block) = block_named(&mut blocks[survivors..], parent) {
            block.members.push(view);
        } else if let Some(block) = block_named(&mut blocks, parent) {
            block.members.push(view);
        } else {
            blocks.push(view);
        }
    }

    blocks.retain(ItemView::is_changed);
    ChangeSet { blocks }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::item::{ItemId, Kind, Line, Placement, Position, TypeRef};

    fn item(name: &str, kind: Kind, sig: &str) -> Item {
        Item {
            id: ItemId {
                path: PathBuf::from("f.go"),
                kind,
                name: name.into(),
            },
            signature: sig.into(),
            shape: sig.into(),
            line: Line(1),
            parent: None,
            refs: Vec::new(),
            placement: Placement::TopLevel,
            footer: None,
        }
    }

    fn member(parent: &str, name: &str, kind: Kind, sig: &str) -> Item {
        let mut i = item(name, kind, sig);
        i.parent = Some(parent.into());
        i
    }

    fn surface(items: Vec<Item>) -> Surface {
        let mut s = Surface::new();
        for i in items {
            s.push(i);
        }
        s
    }

    fn statuses(cs: &ChangeSet) -> Vec<(&str, &'static str)> {
        fn tag(s: &ItemStatus) -> &'static str {
            match s {
                ItemStatus::Added => "added",
                ItemStatus::Removed => "removed",
                ItemStatus::Modified { .. } => "modified",
                ItemStatus::Unchanged => "unchanged",
            }
        }
        cs.blocks
            .iter()
            .map(|b| (b.item.id.name.as_str(), tag(&b.status)))
            .collect()
    }

    #[test]
    fn empty_vs_empty_yields_no_changes() {
        assert!(diff(&Surface::new(), &Surface::new()).is_empty());
    }

    #[test]
    fn added_item_in_head_only() {
        let head = surface(vec![item("A", Kind::Function, "func A()")]);
        let cs = diff(&Surface::new(), &head);
        assert_eq!(statuses(&cs), vec![("A", "added")]);
    }

    #[test]
    fn removed_item_in_base_only() {
        let base = surface(vec![item("A", Kind::Function, "func A()")]);
        let cs = diff(&base, &Surface::new());
        assert_eq!(statuses(&cs), vec![("A", "removed")]);
    }

    #[test]
    fn identical_signatures_yield_no_blocks() {
        let s = surface(vec![item("A", Kind::Function, "func A()")]);
        assert!(diff(&s, &s).is_empty());
    }

    #[test]
    fn same_id_different_signature_is_modified() {
        let base = surface(vec![item("A", Kind::Function, "func A()")]);
        let head = surface(vec![item("A", Kind::Function, "func A(x int)")]);
        let cs = diff(&base, &head);
        match &cs.blocks[0].status {
            ItemStatus::Modified { before } => assert_eq!(before.signature, "func A()"),
            other => panic!("expected Modified, got {other:?}"),
        }
    }

    #[test]
    fn different_kind_with_same_name_is_add_plus_remove() {
        let base = surface(vec![item("Foo", Kind::Struct, "type Foo struct")]);
        let head = surface(vec![item("Foo", Kind::Function, "func Foo()")]);
        let cs = diff(&base, &head);
        assert_eq!(statuses(&cs), vec![("Foo", "added"), ("Foo", "removed")]);
    }

    #[test]
    fn head_order_drives_blocks_removals_last() {
        let base = surface(vec![
            item("Old", Kind::Function, "func Old()"),
            item("B", Kind::Function, "func B()"),
        ]);
        let head = surface(vec![
            item("A", Kind::Function, "func A()"),
            item("B", Kind::Function, "func B(x int)"),
        ]);
        let cs = diff(&base, &head);
        assert_eq!(
            statuses(&cs),
            vec![("A", "added"), ("B", "modified"), ("Old", "removed")]
        );
    }

    #[test]
    fn changed_member_pulls_whole_block_with_context() {
        let base = surface(vec![
            item("Kind", Kind::Enum, "pub enum Kind"),
            member("Kind", "Kind::Function", Kind::Variant, "Kind::Function"),
        ]);
        let head = surface(vec![
            item("Kind", Kind::Enum, "pub enum Kind"),
            member("Kind", "Kind::Function", Kind::Variant, "Kind::Function"),
            member("Kind", "Kind::Field", Kind::Variant, "Kind::Field"),
        ]);
        let cs = diff(&base, &head);
        assert_eq!(cs.blocks.len(), 1);
        let block = &cs.blocks[0];
        // The unchanged parent is kept as the block header…
        assert_eq!(block.status, ItemStatus::Unchanged);
        assert_eq!(block.item.id.name, "Kind");
        // …and the unchanged sibling variant is kept as context.
        assert_eq!(block.members.len(), 2);
        assert_eq!(block.members[0].status, ItemStatus::Unchanged);
        assert_eq!(block.members[0].item.id.name, "Kind::Function");
        assert_eq!(block.members[1].status, ItemStatus::Added);
        assert_eq!(block.members[1].item.id.name, "Kind::Field");
    }

    #[test]
    fn fully_unchanged_block_is_dropped() {
        let s = surface(vec![
            item("Kind", Kind::Enum, "pub enum Kind"),
            member("Kind", "Kind::Function", Kind::Variant, "Kind::Function"),
            item("F", Kind::Function, "fn F()"),
        ]);
        let mut head_items: Vec<Item> = s.iter().cloned().collect();
        head_items[2].signature = "fn F(x: u8)".into();
        head_items[2].shape = "fn F(x: u8)".into();
        let cs = diff(&s, &surface(head_items));
        // Only the function block survives; the untouched enum is gone.
        assert_eq!(statuses(&cs), vec![("F", "modified")]);
    }

    #[test]
    fn removed_member_trails_its_block() {
        let base = surface(vec![
            item("S", Kind::Struct, "struct S"),
            member("S", "S::gone", Kind::Field, "S::gone: u8"),
            member("S", "S::kept", Kind::Field, "S::kept: u8"),
        ]);
        let head = surface(vec![
            item("S", Kind::Struct, "struct S"),
            member("S", "S::kept", Kind::Field, "S::kept: u8"),
        ]);
        let cs = diff(&base, &head);
        assert_eq!(cs.blocks.len(), 1);
        let names: Vec<_> = cs.blocks[0]
            .members
            .iter()
            .map(|m| m.item.id.name.as_str())
            .collect();
        assert_eq!(names, vec!["S::kept", "S::gone"]);
        assert_eq!(cs.blocks[0].members[1].status, ItemStatus::Removed);
    }

    #[test]
    fn removed_composite_keeps_its_members() {
        let base = surface(vec![
            item("S", Kind::Struct, "struct S"),
            member("S", "S::x", Kind::Field, "S::x: u8"),
            member("S", "S::new", Kind::Method, "fn S::new() -> Self"),
            item("F", Kind::Function, "fn F()"),
        ]);
        let cs = diff(&base, &Surface::new());
        // One removal row for the struct, carrying what went with it.
        assert_eq!(statuses(&cs), vec![("S", "removed"), ("F", "removed")]);
        let members = &cs.blocks[0].members;
        let names: Vec<_> = members.iter().map(|m| m.item.id.name.as_str()).collect();
        assert_eq!(names, vec!["S::x", "S::new"]);
        assert!(members.iter().all(|m| m.status == ItemStatus::Removed));
    }

    #[test]
    fn removed_member_attaches_to_its_removal_not_a_same_named_addition() {
        // The struct goes; a function reuses its name. The field it held
        // belongs under the removal row, not the new function's block.
        let base = surface(vec![
            item("Foo", Kind::Struct, "struct Foo"),
            member("Foo", "Foo::x", Kind::Field, "Foo::x: u8"),
        ]);
        let head = surface(vec![item("Foo", Kind::Function, "fn Foo()")]);
        let cs = diff(&base, &head);
        assert_eq!(statuses(&cs), vec![("Foo", "added"), ("Foo", "removed")]);
        let members: Vec<_> = cs.blocks[1]
            .members
            .iter()
            .map(|m| m.item.id.name.as_str())
            .collect();
        assert_eq!(members, vec!["Foo::x"]);
    }

    #[test]
    fn removed_member_seen_before_its_composite_still_attaches() {
        // Rust allows the impl before the type it names.
        let base = surface(vec![
            member("S", "S::new", Kind::Method, "fn S::new() -> Self"),
            item("S", Kind::Struct, "struct S"),
        ]);
        let cs = diff(&base, &Surface::new());
        assert_eq!(cs.blocks.len(), 1);
        assert_eq!(cs.blocks[0].item.id.name, "S");
        let members: Vec<_> = cs.blocks[0]
            .members
            .iter()
            .map(|m| m.item.id.name.as_str())
            .collect();
        assert_eq!(members, vec!["S::new"]);
    }

    #[test]
    fn a_module_block_holds_its_items_and_their_members() {
        let head = surface(vec![
            item("inner", Kind::Module, "mod inner {"),
            member("inner", "inner::S", Kind::Struct, "pub struct S {"),
            member("inner::S", "inner::S::x", Kind::Field, "x: u8,"),
            member("inner", "inner::helper", Kind::Function, "pub fn helper()"),
        ]);
        let cs = diff(&Surface::new(), &head);
        assert_eq!(statuses(&cs), vec![("inner", "added")]);
        let block = &cs.blocks[0];
        let names: Vec<_> = block
            .members
            .iter()
            .map(|m| m.item.id.name.as_str())
            .collect();
        assert_eq!(names, vec!["inner::S", "inner::helper"]);
        let fields: Vec<_> = block.members[0]
            .members
            .iter()
            .map(|m| m.item.id.name.as_str())
            .collect();
        assert_eq!(fields, vec!["inner::S::x"]);
    }

    #[test]
    fn a_change_two_levels_down_keeps_the_block_above_it() {
        let base = surface(vec![
            item("inner", Kind::Module, "mod inner {"),
            member("inner", "inner::S", Kind::Struct, "pub struct S {"),
        ]);
        let head = surface(vec![
            item("inner", Kind::Module, "mod inner {"),
            member("inner", "inner::S", Kind::Struct, "pub struct S {"),
            member("inner::S", "inner::S::x", Kind::Field, "x: u8,"),
        ]);
        let cs = diff(&base, &head);
        // The module and the struct both held still; the field is what
        // moved, and it must not be the only row — the rows it sits
        // inside have to come with it.
        assert_eq!(statuses(&cs), vec![("inner", "unchanged")]);
        assert_eq!(cs.blocks[0].members[0].members[0].status, ItemStatus::Added);
    }

    #[test]
    fn a_removed_module_keeps_the_members_its_items_took() {
        let base = surface(vec![
            item("inner", Kind::Module, "mod inner {"),
            member("inner", "inner::S", Kind::Struct, "pub struct S {"),
            member("inner::S", "inner::S::x", Kind::Field, "x: u8,"),
        ]);
        let cs = diff(&base, &Surface::new());
        assert_eq!(statuses(&cs), vec![("inner", "removed")]);
        let members = &cs.blocks[0].members;
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].item.id.name, "inner::S");
        assert_eq!(members[0].status, ItemStatus::Removed);
        assert_eq!(members[0].members[0].item.id.name, "inner::S::x");
    }

    #[test]
    fn orphan_member_degrades_to_its_own_block() {
        // An impl member for a type declared in another file.
        let head = surface(vec![member(
            "Elsewhere",
            "Elsewhere::m",
            Kind::Method,
            "fn Elsewhere::m()",
        )]);
        let cs = diff(&Surface::new(), &head);
        assert_eq!(statuses(&cs), vec![("Elsewhere::m", "added")]);
    }

    #[test]
    fn moving_an_item_without_changing_its_signature_is_not_a_change() {
        let base = surface(vec![item("A", Kind::Function, "func A()")]);
        let mut moved = item("A", Kind::Function, "func A()");
        moved.line = Line(40);
        let head = surface(vec![moved]);
        assert!(diff(&base, &head).is_empty());
    }

    #[test]
    fn type_index_resolves_names_and_attaches_cross_file_members() {
        let mut client = item("Client", Kind::Struct, "type Client struct");
        client.id.path = PathBuf::from("client.go");
        let mut field = member(
            "Client",
            "Client.timeout",
            Kind::Field,
            "Client.timeout int",
        );
        field.id.path = PathBuf::from("client.go");
        // A method on Client declared in a different file.
        let mut method = member(
            "Client",
            "Client.Close",
            Kind::Method,
            "func (c *Client) Close() error",
        );
        method.id.path = PathBuf::from("client_ext.go");

        let index = TypeIndex::build(&[surface(vec![client, field]), surface(vec![method])]);
        let from = PathBuf::from("elsewhere.go");
        let resolved = index.lookup("Client", &from).unwrap();
        assert_eq!(resolved.def.item.id.name, "Client");
        assert_eq!(resolved.candidates, 1);
        let members: Vec<_> = resolved
            .def
            .members
            .iter()
            .map(|m| m.item.id.name.as_str())
            .collect();
        assert_eq!(members, vec!["Client.timeout", "Client.Close"]);
        // Qualified names fall back to their final segment.
        assert!(index.lookup("pkg.Client", &from).is_some());
        assert!(index.lookup("Missing", &from).is_none());
    }

    #[test]
    fn users_of_inverts_references() {
        let client = item("Client", Kind::Struct, "type Client struct");
        let mut connect = item("Connect", Kind::Function, "func Connect() *Client");
        connect.refs = vec![crate::item::TypeRef::displayed(
            "Client",
            crate::item::Position { line: 1, column: 1 },
        )];
        let mut field = member("Pool", "Pool.client", Kind::Field, "Pool.client sdk.Client");
        field.refs = vec![crate::item::TypeRef::displayed(
            "sdk.Client",
            crate::item::Position { line: 1, column: 1 },
        )];
        let index = TypeIndex::build(&[surface(vec![client, connect, field])]);

        let users: Vec<_> = index
            .users_of("Client")
            .iter()
            .map(|u| u.item.id.name.as_str())
            .collect();
        // Qualified references count by their final segment.
        assert_eq!(users, vec!["Connect", "Pool.client"]);
        assert_eq!(index.users_of("Nobody"), []);
    }

    #[test]
    fn colliding_names_prefer_the_referencing_file() {
        let mut a = item("Config", Kind::Struct, "type Config struct");
        a.id.path = PathBuf::from("server/config.go");
        let mut b = item("Config", Kind::Struct, "type Config struct");
        b.id.path = PathBuf::from("client/config.go");
        let index = TypeIndex::build(&[surface(vec![a]), surface(vec![b])]);

        let near = index
            .lookup("Config", Path::new("client/config.go"))
            .unwrap();
        assert_eq!(near.def.item.id.path, PathBuf::from("client/config.go"));
        assert_eq!(near.candidates, 2);

        // From an unrelated file the pick is arbitrary but the contest
        // is reported.
        let far = index.lookup("Config", Path::new("other.go")).unwrap();
        assert_eq!(far.candidates, 2);
    }

    #[test]
    fn a_resolved_definition_finds_the_item_at_its_site() {
        let mut first = item("Client", Kind::Struct, "type Client struct");
        first.id.path = PathBuf::from("first/client.go");
        first.line = Line(3);
        let mut second = item("Client", Kind::Struct, "type Client struct");
        second.id.path = PathBuf::from("second/client.go");
        second.line = Line(7);
        let index = TypeIndex::build(&[surface(vec![first]), surface(vec![second])]);

        let at_second = Definition {
            path: PathBuf::from("second/client.go"),
            line: Line(7),
        };
        assert_eq!(
            index.at(&at_second, "pkg.Client").unwrap().item.id.path,
            PathBuf::from("second/client.go"),
            "the server's site wins over the first-seen name"
        );
        // A line the index does not know still answers when the file holds
        // one definition of that name, so a small drift keeps the
        // signature rather than dropping to a bare path.
        let nearby = Definition {
            path: PathBuf::from("second/client.go"),
            line: Line(8),
        };
        assert_eq!(
            index.at(&nearby, "Client").unwrap().item.id.path,
            PathBuf::from("second/client.go")
        );
        // A definition outside the indexed tree has no shape to offer.
        let outside = Definition {
            path: PathBuf::from("/usr/local/go/src/io/io.go"),
            line: Line(86),
        };
        assert!(index.at(&outside, "io.Reader").is_none());
    }

    #[test]
    fn resolving_to_inverts_only_resolved_edges() {
        let mut client = item("Client", Kind::Struct, "type Client struct");
        client.id.path = PathBuf::from("a/client.go");
        client.line = Line(4);
        let site = Definition {
            path: PathBuf::from("a/client.go"),
            line: Line(4),
        };
        let mut ours = item("Open", Kind::Function, "func Open() *Client");
        ours.refs = vec![TypeRef {
            name: "Client".into(),
            at: Position { line: 1, column: 1 },
            definition: Some(site),
        }];
        let mut guessed = item("Guess", Kind::Function, "func Guess() *Client");
        guessed.refs = vec![TypeRef::displayed(
            "Client",
            Position { line: 1, column: 1 },
        )];
        let index = TypeIndex::build(&[surface(vec![client, ours, guessed])]);

        let names: Vec<_> = index
            .resolving_to(Path::new("a/client.go"), Line(4))
            .iter()
            .map(|u| u.item.id.name.as_str())
            .collect();
        assert_eq!(names, vec!["Open"], "only the resolved edge inverts");
        // The name tier still carries both, which is the fallback a guess
        // is shown with.
        assert_eq!(index.users_of("Client").len(), 2);
        assert_eq!(index.resolving_to(Path::new("b/client.go"), Line(4)), []);
    }

    #[test]
    fn path_is_part_of_identity() {
        let a = item("F", Kind::Function, "func F()");
        let mut b = item("F", Kind::Function, "func F()");
        b.id.path = PathBuf::from("b.go");
        let cs = diff(&surface(vec![a]), &surface(vec![b]));
        assert_eq!(cs.blocks.len(), 2);
    }
}
