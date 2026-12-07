//! The core IR atom: an `Item` (one API entity) and its stable `ItemId`.
//!
//! `ItemId` is what makes the diff possible — it identifies "the same item"
//! across two Surfaces so the core can tell *modified* (same id, different
//! shape) from *added + removed* (different ids). `signature` is the
//! declaration as the source writes it, for display; `shape` is that
//! declaration with any body stripped, for comparison.
//!
//! The disambiguator is currently just a string baked into `name`:
//! plain functions, structs, interfaces, types, consts, vars use their
//! identifier, a module's items carry the module path in front of it
//! (`inner::Thing`, `inner::S::field`), and methods use `Receiver.Method`
//! (Go) or `Type::method` / `<Type as Trait>::method` (Rust). Every
//! name is derived from the source's own identifiers, never from the
//! order a traversal happens to walk in, so identity holds when
//! unrelated items move. Richer disambiguators can extend the type later
//! without breaking the matching contract.
//!
//! A `TypeRef` carries the position the source writes it at, so a
//! semantic producer can ask a language server what it resolves to and
//! fill in `definition`. Nothing in item identity or shape depends on
//! it: an edge is display and navigation, never what makes an item
//! modified.

use std::fmt;
use std::path::PathBuf;

/// A 1-based source line, counted the way an editor's `+N` flag counts
/// them. Carried for navigation and serialization; never part of item
/// identity, and never what makes an item read as modified.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Line(pub(crate) u32);

impl fmt::Display for Line {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Where a name is written in a source file: a 1-based line and a
/// 1-based byte column within it. Byte columns, not display columns,
/// because that is what the producer's parse and the language server's
/// protocol can both address.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Position {
    pub(crate) line: u32,
    pub(crate) column: u32,
}

/// The definition a `TypeRef` resolves to: where the language server
/// says the referenced type is declared, within the tree that resolver
/// read. Repo-root-relative for a definition inside the repository;
/// absolute for one outside it — the standard library, a dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Definition {
    pub(crate) path: PathBuf,
    pub(crate) line: Line,
}

/// A reference from an item's declaration to a type it uses, as written
/// in the source (pointer/reference sugar stripped), and where the
/// source writes it. `definition` separates the tiers: `None` is the
/// displayed tier — a name a producer saw, resolved no further; `Some`
/// is the semantic tier — the item the name actually points to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TypeRef {
    pub(crate) name: String,
    pub(crate) at: Position,
    pub(crate) definition: Option<Definition>,
}

impl TypeRef {
    /// A reference as the source writes it, resolved no further.
    pub(crate) fn displayed(name: impl Into<String>, at: Position) -> Self {
        Self {
            name: name.into(),
            at,
            definition: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Item {
    pub(crate) id: ItemId,
    /// The declaration as written at the ref: whole source lines with
    /// the first line's indentation removed. Several lines when the
    /// declaration itself is several lines. Nothing here is synthesized:
    /// a frontend printing it shows the file's own text.
    pub(crate) signature: String,
    /// The declaration's shape: the same text without any body or
    /// initializer, whitespace collapsed. This, not `signature`, decides
    /// whether an item is modified — a one-line body shares its line
    /// with the declaration, and editing it is not a change in shape.
    pub(crate) shape: String,
    /// Where the item's declaration starts at the ref it was extracted
    /// from.
    pub(crate) line: Line,
    /// The composite this item is a member of — the *name* of the
    /// enclosing module, struct, interface, enum, or trait (or a method's
    /// receiver type), qualified by the module path when that composite
    /// is itself declared inside one (`inner::S`). A name, not an
    /// `ItemId`: a producer sees one file, and the parent of an `impl`
    /// member may be declared in another. Grouping resolves it against
    /// the same file's items, at any depth, and degrades to a flat row
    /// when nothing matches.
    pub(crate) parent: Option<String>,
    /// Types this item's signature references, in source order, deduped.
    pub(crate) refs: Vec<TypeRef>,
    /// Where the source writes the declaration: top level, inside the
    /// parent composite's own braces, or inside a block spelled out in
    /// the source (an `impl`).
    pub(crate) placement: Placement,
    /// The line that closes the block this declaration opens, as
    /// written, when the source writes its contents on later lines.
    /// `None` when the declaration is complete as written — including a
    /// one-line body, which is displayed rather than elided.
    pub(crate) footer: Option<String>,
}

/// Where the source writes an item's declaration, relative to the
/// composite a review groups it under. Rendering needs it because a
/// member is only written inside its parent's braces when the source
/// says so: a Go method hangs off its receiver type but sits at the
/// file's top level, and a Rust method sits in its `impl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Placement {
    /// At the file's top level. Also where a Go method sits, reviewed
    /// beside the type its receiver names.
    TopLevel,
    /// Inside the braces of the composite the review groups this item
    /// under: a struct field, an enum variant, a trait or interface
    /// member.
    Body,
    /// Inside a block the source spells out — an `impl` block.
    Block(Block),
}

/// A block of source text as written: the lines that open it and the
/// line that closes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Block {
    pub(crate) header: String,
    pub(crate) footer: String,
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub(crate) struct ItemId {
    pub(crate) path: PathBuf,
    pub(crate) kind: Kind,
    pub(crate) name: String,
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub(crate) enum Kind {
    Function,
    Method,
    Struct,
    Interface,
    Type,
    TypeAlias,
    Const,
    Var,
    // Rust adds these to the shared shapes above. `Enum` and `Trait` are
    // Rust's analogues to a Go struct/interface; `Static` to a top-level
    // `var`. They stay distinct so a struct and an enum (or a const and a
    // static) of the same name never collide on identity. `Module` is
    // Rust's namespace: an item of its own, so a module that appears or
    // vanishes shows as that, and so the items declared inside it group
    // under it the way a struct's fields group under the struct.
    Enum,
    Trait,
    Static,
    Module,
    // Members of a composite item, named `Parent.child` (Go) or
    // `Parent::child` (Rust). Extracted as their own items so a field or
    // variant change diffs to exactly that member, not a whole-type blur.
    // Distinct from `Method` so `Client.Close` the interface requirement
    // and `Client.Close` the concrete method never collide on identity.
    Field,
    InterfaceMethod,
    // Rust-side members: enum variants, trait-declared methods (required
    // or default), and associated types in traits and impls. Associated
    // consts reuse `Const` — their `Parent::NAME` id cannot collide with
    // a top-level const.
    Variant,
    TraitMethod,
    AssocType,
}

impl Kind {
    /// The kind as a `snake_case` word, for serialized output.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Method => "method",
            Self::Struct => "struct",
            Self::Interface => "interface",
            Self::Type => "type",
            Self::TypeAlias => "type_alias",
            Self::Const => "const",
            Self::Var => "var",
            Self::Enum => "enum",
            Self::Trait => "trait",
            Self::Static => "static",
            Self::Module => "module",
            Self::Field => "field",
            Self::InterfaceMethod => "interface_method",
            Self::Variant => "variant",
            Self::TraitMethod => "trait_method",
            Self::AssocType => "assoc_type",
        }
    }
}
