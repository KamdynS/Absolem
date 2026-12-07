//! Tree-sitter-based extraction of Rust items.
//!
//! Walks the file's items, mirroring the Go producer. Each item's
//! `signature` is the declaration as the file writes it: whole source
//! lines, sliced by byte range, never regenerated. A body or
//! initialiser written on later lines is elided and the line that closes
//! it carried in `footer`; one written on the declaration's own line is
//! displayed with it.
//!
//! Composite items are descended, mirroring the Go producer: struct
//! fields, enum variants, trait members, and impl members each become
//! their own `Item` named `Parent::member` (`<Type as Trait>::method`
//! for trait impls), so a member change diffs to exactly that member.
//! An inline `mod name { … }` is a composite too: it is an item of its
//! own, and the items written inside its braces are its members, named
//! the way Rust names them (`inner::Thing`, `inner::S::field`). A
//! `mod foo;` names another file and writes nothing here; the items it
//! points at are extracted from that file.
//!
//! `placement` records where the source writes an item — at the file's
//! top level, inside the braces of the composite it belongs to, or
//! inside the `impl` block it belongs to — so a frontend can print the
//! line the file prints. A body written on a single line has no member
//! lines of its own, so it stays whole in its composite's declaration.
//!
//! Deliberately not extracted: unions, macros, and fields of individual
//! enum variants (the variant's declaration, braces included, is its
//! signature). Each is a later refinement, not a silent gap.

use std::path::Path;

use tree_sitter::{Node, Parser};

use crate::item::{Block, Item, ItemId, Kind, Line, Placement, TypeRef};
use crate::producer::{
    Declaration, ExtractOptions, Extraction, Producer, ProducerError, closing_line, declaration,
    parse_clean, position, shape, spans_lines,
};
use crate::surface::Surface;

/// Collects the type names a declaration references — `type_identifier`
/// nodes — in source order, deduped, skipping `Self`, `exclude`d names
/// (the item's own type and its declared generic parameters), and
/// everything at or past `cut` (the body/initialiser). Primitives are a
/// different node kind, so they never appear.
fn collect_refs(
    node: Node<'_>,
    source: &str,
    cut: Option<usize>,
    exclude: &[&str],
) -> Vec<TypeRef> {
    let mut out: Vec<TypeRef> = Vec::new();
    let mut push = |node: Node<'_>| {
        let text = &source[node.byte_range()];
        if text == "Self" || exclude.contains(&text) {
            return;
        }
        if out.iter().all(|r| r.name != text) {
            out.push(TypeRef::displayed(text, position(node)));
        }
    };
    collect_refs_into(node, cut, &mut push);
    out
}

fn collect_refs_into(node: Node<'_>, cut: Option<usize>, push: &mut impl FnMut(Node<'_>)) {
    if cut.is_some_and(|c| node.start_byte() >= c) {
        return;
    }
    if node.kind() == "type_identifier" {
        push(node);
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_refs_into(child, cut, push);
    }
}

/// The generic parameter names a node declares (`T`, `E`) — uses of
/// these are not references to API types.
fn type_param_names<'a>(node: Node<'_>, source: &'a str) -> Vec<&'a str> {
    let Some(params) = node.child_by_field_name("type_parameters") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut cursor = params.walk();
    for param in params.named_children(&mut cursor) {
        if let Some(name) = first_type_identifier(param, source) {
            out.push(name);
        }
    }
    out
}

pub(crate) struct RustProducer {
    parser: Parser,
}

/// Where the items being extracted sit, which decides how their names are
/// qualified and where a frontend prints them: the file's top level, or
/// the braces of an inline module.
struct Scope {
    /// The module path every name in this scope carries in front: empty
    /// at the file's top level, `inner::` inside `mod inner`.
    prefix: String,
    /// The composite the source writes these items inside — the module
    /// they belong to, named the way that module's own item is.
    parent: Option<String>,
    /// Where the source writes them, relative to that composite.
    placement: Placement,
}

impl Scope {
    const fn top() -> Self {
        Self {
            prefix: String::new(),
            parent: None,
            placement: Placement::TopLevel,
        }
    }

    /// The scope inside `mod name { … }`, whose items are the module's
    /// members.
    fn module(&self, name: &str) -> Self {
        let qualified = self.qualify(name);
        Self {
            prefix: format!("{qualified}::"),
            parent: Some(qualified),
            placement: Placement::Body,
        }
    }

    /// The name an item declared in this scope carries: its identifier,
    /// prefixed by the module path it sits under.
    fn qualify(&self, name: &str) -> String {
        format!("{}{}", self.prefix, name)
    }
}

impl RustProducer {
    pub(crate) fn new() -> Result<Self, ProducerError> {
        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_rust::LANGUAGE.into())?;
        Ok(Self { parser })
    }
}

impl Producer for RustProducer {
    fn extract(
        &mut self,
        path: &Path,
        source: &str,
        options: ExtractOptions,
    ) -> Result<Extraction, ProducerError> {
        // Cargo's integration tests live under a `tests/` directory: every
        // file there is test code whole, so there is nothing to parse.
        if !options.include_tests && in_tests_dir(path) {
            return Ok(Extraction::tests_only());
        }
        let tree = parse_clean(&mut self.parser, source)?;
        let root = tree.root_node();
        let mut surface = Surface::new();
        let mut tests_excluded = false;
        let scope = Scope::top();
        let mut cursor = root.walk();
        for child in root.children(&mut cursor) {
            extract_into(
                child,
                source,
                path,
                &scope,
                options,
                &mut tests_excluded,
                &mut surface,
            );
        }
        Ok(Extraction {
            surface,
            tests_excluded,
        })
    }
}

fn extract_into(
    node: Node<'_>,
    source: &str,
    path: &Path,
    scope: &Scope,
    options: ExtractOptions,
    tests_excluded: &mut bool,
    out: &mut Surface,
) {
    // Test code leaves the surface whole: a `#[cfg(test)]` module takes
    // the items nested in it along, since the walk never descends.
    if !options.include_tests && is_test_item(node, source) {
        *tests_excluded = true;
        return;
    }
    // Node kinds are strings defined by the vendored grammar; the
    // tree-sitter bindings generate no Rust enum for them, so string
    // matching is the supported dispatch form.
    match node.kind() {
        "function_item" => push_named(
            node,
            source,
            path,
            scope,
            Kind::Function,
            body_cut(node),
            out,
        ),
        "struct_item" => {
            push_named(node, source, path, scope, Kind::Struct, body_cut(node), out);
            extract_struct_fields(node, source, path, scope, out);
        }
        "enum_item" => {
            push_named(node, source, path, scope, Kind::Enum, body_cut(node), out);
            extract_variants(node, source, path, scope, out);
        }
        "trait_item" => {
            push_named(node, source, path, scope, Kind::Trait, body_cut(node), out);
            extract_trait_members(node, source, path, scope, out);
        }
        "type_item" => push_named(node, source, path, scope, Kind::TypeAlias, None, out),
        "const_item" => push_named(node, source, path, scope, Kind::Const, value_cut(node), out),
        "static_item" => push_named(
            node,
            source,
            path,
            scope,
            Kind::Static,
            value_cut(node),
            out,
        ),
        "mod_item" => extract_module(node, source, path, scope, options, tests_excluded, out),
        "impl_item" => extract_impl(node, source, path, scope, out),
        // Skipped: attributes, `use`, a `mod foo;` that names another
        // file, `extern` blocks, unions, and macros. None contribute API
        // shape to this file.
        _ => {}
    }
}

/// An inline module: an item whose body is its braces, and whose members
/// are the items written inside them, named by the module path. A
/// `mod foo;` names another file — its contents are that file's items —
/// so the declaration itself contributes nothing here.
fn extract_module(
    node: Node<'_>,
    source: &str,
    path: &Path,
    scope: &Scope,
    options: ExtractOptions,
    tests_excluded: &mut bool,
    out: &mut Surface,
) {
    let Some(body) = node.child_by_field_name("body") else {
        return;
    };
    // A module written on one line is displayed whole, contents
    // included, so its shape covers the line: an edit inside it reads as
    // a modified module. Its contents are not extracted for the same
    // reason a one-line struct's fields are not — they are already on
    // screen, and a change to one is a change to the line.
    let one_line = !spans_lines(body);
    let shape_cut = (!one_line).then(|| body.start_byte());
    push_named(node, source, path, scope, Kind::Module, shape_cut, out);
    if one_line {
        return;
    }
    let Some(name) = name_field(node, source) else {
        return;
    };
    let inner = scope.module(name);
    let mut cursor = body.walk();
    for child in body.children(&mut cursor) {
        extract_into(child, source, path, &inner, options, tests_excluded, out);
    }
}

/// Whether the file lives under a `tests/` directory — Cargo's home for
/// integration tests, where every file is test code whole.
fn in_tests_dir(path: &Path) -> bool {
    path.components()
        .any(|component| component.as_os_str() == std::ffi::OsStr::new("tests"))
}

/// Whether an item is test code extraction leaves out: it carries
/// `#[test]`, `#[tokio::test]`, `#[rstest]`, or `#[cfg(test)]`.
fn is_test_item(node: Node<'_>, source: &str) -> bool {
    matches!(
        node.kind(),
        "function_item"
            | "struct_item"
            | "enum_item"
            | "trait_item"
            | "type_item"
            | "const_item"
            | "static_item"
            | "mod_item"
            | "impl_item"
    ) && preceding_attributes(node)
        .iter()
        .any(|attribute| marks_test(*attribute, source))
}

/// The attribute items written above `node`, in source order. This
/// grammar writes an attribute as the item's sibling, so the walk steps
/// back from the item, over comments that may sit between the two.
fn preceding_attributes(node: Node<'_>) -> Vec<Node<'_>> {
    let mut found = Vec::new();
    let mut previous = node.prev_sibling();
    while let Some(sibling) = previous {
        match sibling.kind() {
            "attribute_item" => found.push(sibling),
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        previous = sibling.prev_sibling();
    }
    found.reverse();
    found
}

/// Whether one attribute marks test code: `#[test]`, `#[tokio::test]`,
/// `#[rstest]`, or `#[cfg(test)]`. Its text is compared with whitespace
/// removed, so `#[ cfg ( test ) ]` counts too.
fn marks_test(attribute_item: Node<'_>, source: &str) -> bool {
    let Some(attribute) = attribute_item.named_child(0) else {
        return false;
    };
    if attribute.kind() != "attribute" {
        return false;
    }
    let text: String = source[attribute.byte_range()]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    matches!(
        text.as_str(),
        "test" | "tokio::test" | "rstest" | "cfg(test)"
    )
}

/// The exclude list for reference collection on an item: its own name
/// plus its declared generic parameters.
fn own_excludes<'a>(node: Node<'_>, source: &'a str) -> Vec<&'a str> {
    let mut excludes = type_param_names(node, source);
    if let Some(name) = name_field(node, source) {
        excludes.push(name);
    }
    excludes
}

/// One `Item` per struct field on a line of its own. Named fields key as
/// `Struct::field`; tuple fields key positionally as `Struct::0`,
/// `Struct::1`, …. A body written on one line has no member lines of its
/// own, so it stays whole in the struct's declaration.
fn extract_struct_fields(
    node: Node<'_>,
    source: &str,
    path: &Path,
    scope: &Scope,
    out: &mut Surface,
) {
    let Some(name) = name_field(node, source) else {
        return;
    };
    let parent = scope.qualify(name);
    let Some(body) = elidable(node) else {
        return;
    };
    if !spans_lines(body) {
        return;
    }
    let excludes = own_excludes(node, source);
    match body.kind() {
        "field_declaration_list" => {
            let mut cursor = body.walk();
            for field in body.named_children(&mut cursor) {
                if field.kind() != "field_declaration" {
                    continue;
                }
                let Some(field_name) = name_field(field, source) else {
                    continue;
                };
                push_member(
                    field,
                    source,
                    path,
                    Kind::Field,
                    format!("{parent}::{field_name}"),
                    &parent,
                    Placement::Body,
                    None,
                    &excludes,
                    out,
                );
            }
        }
        "ordered_field_declaration_list" => {
            let mut cursor = body.walk();
            let mut index = 0usize;
            let mut taken_row = None;
            for child in body.named_children(&mut cursor) {
                // The list's `type` children are the fields; a
                // `visibility_modifier` sits before its type as a sibling.
                if child.kind() == "visibility_modifier" || child.kind() == "attribute_item" {
                    continue;
                }
                let row = child.start_position().row;
                if taken_row != Some(row) {
                    push_member(
                        child,
                        source,
                        path,
                        Kind::Field,
                        format!("{parent}::{index}"),
                        &parent,
                        Placement::Body,
                        None,
                        &excludes,
                        out,
                    );
                    taken_row = Some(row);
                }
                index += 1;
            }
        }
        _ => {}
    }
}

/// One `Item` per enum variant on a line of its own, `Enum::Variant`,
/// with the variant's declaration as written — payload included.
fn extract_variants(node: Node<'_>, source: &str, path: &Path, scope: &Scope, out: &mut Surface) {
    let Some(name) = name_field(node, source) else {
        return;
    };
    let parent = scope.qualify(name);
    let Some(body) = elidable(node) else {
        return;
    };
    if !spans_lines(body) {
        return;
    }
    let excludes = own_excludes(node, source);
    let mut cursor = body.walk();
    for variant in body.named_children(&mut cursor) {
        if variant.kind() != "enum_variant" {
            continue;
        }
        let Some(variant_name) = name_field(variant, source) else {
            continue;
        };
        push_member(
            variant,
            source,
            path,
            Kind::Variant,
            format!("{parent}::{variant_name}"),
            &parent,
            Placement::Body,
            None,
            &excludes,
            out,
        );
    }
}

/// One `Item` per trait member: required and default methods
/// (`TraitMethod`), associated types (`AssocType`), and associated
/// consts (`Const`).
fn extract_trait_members(
    node: Node<'_>,
    source: &str,
    path: &Path,
    scope: &Scope,
    out: &mut Surface,
) {
    let Some(name) = name_field(node, source) else {
        return;
    };
    let parent = scope.qualify(name);
    let Some(body) = elidable(node) else {
        return;
    };
    if !spans_lines(body) {
        return;
    }
    let parent_excludes = own_excludes(node, source);
    let mut cursor = body.walk();
    for member in body.named_children(&mut cursor) {
        let kind = match member.kind() {
            "function_signature_item" | "function_item" => Kind::TraitMethod,
            "associated_type" => Kind::AssocType,
            "const_item" => Kind::Const,
            _ => continue,
        };
        let Some(member_name) = name_field(member, source) else {
            continue;
        };
        let mut excludes = parent_excludes.clone();
        excludes.extend(type_param_names(member, source));
        let shape_cut = match kind {
            Kind::Const => value_cut(member),
            Kind::AssocType => None,
            _ => body_cut(member),
        };
        push_member(
            member,
            source,
            path,
            kind,
            format!("{parent}::{member_name}"),
            &parent,
            Placement::Body,
            shape_cut,
            &excludes,
            out,
        );
    }
}

/// Pushes one item whose identifier is in the `name` field, named by the
/// module path it sits under and written where the scope says.
fn push_named(
    node: Node<'_>,
    source: &str,
    path: &Path,
    scope: &Scope,
    kind: Kind,
    shape_cut: Option<usize>,
    out: &mut Surface,
) {
    let Some(name) = name_field(node, source) else {
        return;
    };
    let elided = elidable(node);
    let declaration = declaration(source, node, elided);
    let cut = cut(&declaration, elided);
    out.push(Item {
        id: ItemId {
            path: path.to_path_buf(),
            kind,
            name: scope.qualify(name),
        },
        signature: declaration.text,
        shape: shape(source, node, shape_cut),
        line: start_line(node),
        parent: scope.parent.clone(),
        refs: collect_refs(node, source, cut, &own_excludes(node, source)),
        placement: scope.placement.clone(),
        footer: declaration.footer,
    });
}

/// Descends one `impl` block, emitting each member: methods, associated
/// consts, and associated types. The receiver type is reduced to its base
/// identifier (so `impl Foo<T>` and `impl Foo<U>` share `Foo::method`); a
/// trait impl qualifies the name with the trait.
fn extract_impl(node: Node<'_>, source: &str, path: &Path, scope: &Scope, out: &mut Surface) {
    let Some(type_node) = node.child_by_field_name("type") else {
        return;
    };
    let Some(receiver) = first_type_identifier(type_node, source) else {
        return;
    };
    let type_name = scope.qualify(receiver);
    let trait_name = node
        .child_by_field_name("trait")
        .and_then(|t| first_type_identifier(t, source));

    let Some(body) = node.child_by_field_name("body") else {
        return;
    };
    if !spans_lines(body) {
        return;
    }
    let block = Block {
        header: declaration(source, node, Some(body)).text,
        footer: closing_line(source, body),
    };
    let mut impl_excludes = type_param_names(node, source);
    // The bare name as written: that is how this declaration spells the
    // type when it mentions it, so that is what a reference walk sees.
    impl_excludes.push(receiver);
    if let Some(tr) = trait_name {
        impl_excludes.push(tr);
    }
    let mut cursor = body.walk();
    for child in body.children(&mut cursor) {
        let kind = match child.kind() {
            "function_item" => Kind::Method,
            "const_item" => Kind::Const,
            "type_item" => Kind::AssocType,
            _ => continue,
        };
        let Some(member) = name_field(child, source) else {
            continue;
        };
        let qualified = trait_name.map_or_else(
            || format!("{type_name}::{member}"),
            |tr| format!("<{type_name} as {tr}>::{member}"),
        );
        let mut excludes = impl_excludes.clone();
        excludes.extend(type_param_names(child, source));
        let shape_cut = match kind {
            Kind::Const => value_cut(child),
            Kind::AssocType => None,
            _ => body_cut(child),
        };
        push_member(
            child,
            source,
            path,
            kind,
            qualified,
            &type_name,
            Placement::Block(block.clone()),
            shape_cut,
            &excludes,
            out,
        );
    }
}

/// Pushes one member of a composite item: its id is `qualified`, its
/// signature is the declaration as written, and its parent is the name of
/// the composite it belongs to — module-qualified when that composite is
/// declared inside an inline module. `placement` says where the source
/// writes it. `exclude` names never become refs: the parent, its generic
/// parameters, and the member's own.
#[allow(clippy::too_many_arguments)]
fn push_member(
    node: Node<'_>,
    source: &str,
    path: &Path,
    kind: Kind,
    qualified: String,
    parent: &str,
    placement: Placement,
    shape_cut: Option<usize>,
    exclude: &[&str],
    out: &mut Surface,
) {
    let elided = elidable(node);
    let declaration = declaration(source, node, elided);
    let cut = cut(&declaration, elided);
    out.push(Item {
        id: ItemId {
            path: path.to_path_buf(),
            kind,
            name: qualified,
        },
        signature: declaration.text,
        shape: shape(source, node, shape_cut),
        line: start_line(node),
        parent: Some(parent.to_owned()),
        refs: collect_refs(node, source, cut, exclude),
        placement,
        footer: declaration.footer,
    });
}

/// Where a function's body starts.
fn body_cut(node: Node<'_>) -> Option<usize> {
    node.child_by_field_name("body")
        .map(|body| body.start_byte())
}

/// Where a const or static's initializer starts.
fn value_cut(node: Node<'_>) -> Option<usize> {
    node.child_by_field_name("value")
        .map(|value| value.start_byte())
}

/// The part of a declaration a review elides: a body block, a struct's
/// field list (an enum variant's variants-in-braces included), or a
/// const/static's initialiser.
fn elidable(node: Node<'_>) -> Option<Node<'_>> {
    node.child_by_field_name("body")
        .or_else(|| node.child_by_field_name("value"))
        .or_else(|| {
            let mut cursor = node.walk();
            node.children(&mut cursor).find(|child| {
                matches!(
                    child.kind(),
                    "field_declaration_list" | "ordered_field_declaration_list"
                )
            })
        })
}

/// The byte where a reference walk stops: a declaration's elided
/// contents start there, so nothing inside them counts as a reference.
/// A declaration displayed whole — including a one-line body — is walked
/// to its end, since its types are on screen.
fn cut(declaration: &Declaration, node: Option<Node<'_>>) -> Option<usize> {
    declaration
        .footer
        .is_some()
        .then(|| node.map(|node| node.start_byte()))
        .flatten()
}

/// The 1-based line a node's declaration starts on.
fn start_line(node: Node<'_>) -> Line {
    Line(u32::try_from(node.start_position().row + 1).unwrap_or(u32::MAX))
}

fn name_field<'a>(node: Node<'_>, source: &'a str) -> Option<&'a str> {
    node.child_by_field_name("name")
        .map(|n| &source[n.byte_range()])
}

/// First `type_identifier` in a pre-order walk of a type node. Reduces
/// `Foo`, `Foo<T>`, `&mut Foo`, `Box<Foo>` all to `Foo` — the base type a
/// method hangs off.
fn first_type_identifier<'a>(node: Node<'_>, source: &'a str) -> Option<&'a str> {
    if node.kind() == "type_identifier" {
        return Some(&source[node.byte_range()]);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if let Some(found) = first_type_identifier(child, source) {
            return Some(found);
        }
    }
    None
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::producer::Producer;

    fn extract(source: &str) -> Vec<Item> {
        items(&extract_with("f.rs", source, ExtractOptions::all()))
    }

    fn extract_with(path: &str, source: &str, options: ExtractOptions) -> Extraction {
        let mut p = RustProducer::new().unwrap();
        p.extract(&PathBuf::from(path), source, options).unwrap()
    }

    fn items(extraction: &Extraction) -> Vec<Item> {
        extraction.surface.iter().cloned().collect()
    }

    fn without_tests(source: &str) -> Extraction {
        extract_with(
            "f.rs",
            source,
            ExtractOptions {
                include_tests: false,
            },
        )
    }

    #[test]
    fn syntax_errors_are_a_parse_failure_not_an_empty_surface() {
        let mut p = RustProducer::new().unwrap();
        assert!(matches!(
            p.extract(
                &PathBuf::from("f.rs"),
                "pub fn broken( {\n",
                ExtractOptions::all()
            ),
            Err(ProducerError::Parse)
        ));
    }

    #[test]
    fn a_binding_named_raw_used_by_reference_parses() {
        // tree-sitter-rust before 0.24 read every `&raw` as the start of a
        // raw-pointer expression, so a file taking a reference to a binding
        // named `raw` was a syntax error (tree-sitter-rust#277, fixed by
        // tree-sitter-rust#288).
        let item = only(concat!(
            "fn ls_files(raw: &str) -> Vec<&str> {\n",
            "    let head = &raw[0..4];\n",
            "    let whole = &raw;\n",
            "    let ptr = unsafe { &raw const raw };\n",
            "    whole.split('\\0').chain(head).collect()\n",
            "}\n",
        ));
        assert_eq!(item.id.kind, Kind::Function);
        assert_eq!(item.id.name, "ls_files");
        assert_eq!(item.signature, "fn ls_files(raw: &str) -> Vec<&str> {");
        assert_eq!(item.footer.as_deref(), Some("}"));
    }

    fn only(source: &str) -> Item {
        let items = extract(source);
        assert_eq!(items.len(), 1, "expected exactly one item: {items:?}");
        items.into_iter().next().unwrap()
    }

    #[test]
    fn function_carries_its_declaration_line_and_elides_the_body() {
        let item = only("pub fn connect(addr: &str) -> Client<String> {\n    todo!()\n}\n");
        assert_eq!(item.id.kind, Kind::Function);
        assert_eq!(item.id.name, "connect");
        assert_eq!(
            item.signature,
            "pub fn connect(addr: &str) -> Client<String> {"
        );
        assert_eq!(item.footer.as_deref(), Some("}"));
        assert_eq!(item.placement, Placement::TopLevel);
    }

    #[test]
    fn a_one_line_body_is_displayed_rather_than_elided() {
        let item = only("fn helper() {}\n");
        assert_eq!(item.signature, "fn helper() {}");
        assert_eq!(item.footer, None);
    }

    #[test]
    fn a_wrapped_declaration_is_kept_line_for_line() {
        let item = only("pub fn f(\n    a: i32,\n    b: i32,\n) -> i32 {\n    a\n}\n");
        assert_eq!(
            item.signature,
            "pub fn f(\n    a: i32,\n    b: i32,\n) -> i32 {"
        );
        assert_eq!(item.footer.as_deref(), Some("}"));
    }

    #[test]
    fn braced_struct_emits_header_then_the_field_lines() {
        let items = extract("pub struct Client<T> {\n    timeout: u64,\n    pub retries: u8,\n}\n");
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].id.kind, Kind::Struct);
        assert_eq!(items[0].id.name, "Client");
        assert_eq!(items[0].signature, "pub struct Client<T> {");
        assert_eq!(items[0].footer.as_deref(), Some("}"));
        assert_eq!(items[1].id.kind, Kind::Field);
        assert_eq!(items[1].id.name, "Client::timeout");
        assert_eq!(items[1].signature, "timeout: u64,");
        assert_eq!(items[1].placement, Placement::Body);
        assert_eq!(items[1].parent.as_deref(), Some("Client"));
        assert_eq!(items[2].id.name, "Client::retries");
        assert_eq!(items[2].signature, "pub retries: u8,");
        assert_eq!(items[2].line.0, 3);
    }

    #[test]
    fn a_one_line_tuple_struct_stays_whole() {
        let item = only("pub struct Pair(pub u32, String);\n");
        assert_eq!(item.id.kind, Kind::Struct);
        assert_eq!(item.signature, "pub struct Pair(pub u32, String);");
        assert_eq!(item.footer, None);
    }

    #[test]
    fn a_wrapped_tuple_struct_keeps_its_field_lines() {
        let items = extract("pub struct Pair(\n    pub u32,\n    String,\n);\n");
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].signature, "pub struct Pair(");
        assert_eq!(items[0].footer.as_deref(), Some(");"));
        assert_eq!(items[1].id.name, "Pair::0");
        assert_eq!(items[1].signature, "pub u32,");
        assert_eq!(items[2].id.name, "Pair::1");
        assert_eq!(items[2].signature, "String,");
    }

    #[test]
    fn unit_struct_keeps_its_semicolon() {
        let item = only("struct Unit;\n");
        assert_eq!(item.signature, "struct Unit;");
    }

    #[test]
    fn enum_emits_header_then_the_variant_lines() {
        let items = extract(
            "pub enum State {\n    Idle,\n    Running(u32),\n    Failed { code: i32 },\n}\n",
        );
        assert_eq!(items.len(), 4);
        assert_eq!(items[0].id.kind, Kind::Enum);
        assert_eq!(items[0].signature, "pub enum State {");
        assert_eq!(items[0].footer.as_deref(), Some("}"));
        assert_eq!(items[1].id.kind, Kind::Variant);
        assert_eq!(items[1].id.name, "State::Idle");
        assert_eq!(items[1].signature, "Idle,");
        assert_eq!(items[2].signature, "Running(u32),");
        assert_eq!(items[3].signature, "Failed { code: i32 },");
    }

    #[test]
    fn a_wrapped_variant_elides_its_fields() {
        let items = extract("pub enum E {\n    V {\n        a: u8,\n    },\n}\n");
        assert_eq!(items[1].id.name, "E::V");
        assert_eq!(items[1].signature, "V {");
        assert_eq!(items[1].footer.as_deref(), Some("},"));
    }

    #[test]
    fn trait_emits_header_then_the_member_lines() {
        let items = extract(concat!(
            "pub trait Reader {\n",
            "    const CHUNK: usize = 8;\n",
            "    type Item;\n",
            "    fn read(&self) -> usize;\n",
            "    fn ready(&self) -> bool { true }\n",
            "}\n",
        ));
        assert_eq!(items.len(), 5);
        assert_eq!(items[0].id.kind, Kind::Trait);
        assert_eq!(items[0].signature, "pub trait Reader {");
        assert_eq!(items[1].id.kind, Kind::Const);
        assert_eq!(items[1].id.name, "Reader::CHUNK");
        assert_eq!(items[1].signature, "const CHUNK: usize = 8;");
        assert_eq!(items[2].id.kind, Kind::AssocType);
        assert_eq!(items[2].signature, "type Item;");
        assert_eq!(items[3].id.kind, Kind::TraitMethod);
        assert_eq!(items[3].id.name, "Reader::read");
        assert_eq!(items[3].signature, "fn read(&self) -> usize;");
        assert_eq!(items[3].footer, None);
        // A default method is still a trait method; its one-line body
        // stays part of the line.
        assert_eq!(items[4].id.kind, Kind::TraitMethod);
        assert_eq!(items[4].signature, "fn ready(&self) -> bool { true }");
    }

    #[test]
    fn type_alias_keeps_its_line() {
        let item = only("pub type Name = String;\n");
        assert_eq!(item.id.kind, Kind::TypeAlias);
        assert_eq!(item.signature, "pub type Name = String;");
    }

    #[test]
    fn const_keeps_its_line_including_the_value() {
        let item = only("pub const MAX: u32 = 100;\n");
        assert_eq!(item.id.kind, Kind::Const);
        assert_eq!(item.id.name, "MAX");
        assert_eq!(item.signature, "pub const MAX: u32 = 100;");
    }

    #[test]
    fn static_keeps_its_line() {
        let item = only("pub static mut COUNT: i64 = 0;\n");
        assert_eq!(item.id.kind, Kind::Static);
        assert_eq!(item.id.name, "COUNT");
        assert_eq!(item.signature, "pub static mut COUNT: i64 = 0;");
    }

    #[test]
    fn inherent_method_keyed_by_type() {
        let items = extract(
            "impl Client<String> {\n    pub fn close(&mut self) -> Result<(), Error> { Ok(()) }\n}\n",
        );
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id.kind, Kind::Method);
        assert_eq!(items[0].id.name, "Client::close");
        assert_eq!(
            items[0].signature,
            "pub fn close(&mut self) -> Result<(), Error> { Ok(()) }"
        );
        assert_eq!(
            items[0].placement,
            Placement::Block(Block {
                header: "impl Client<String> {".into(),
                footer: "}".into(),
            })
        );
    }

    #[test]
    fn trait_impl_method_is_qualified_by_trait() {
        let items = extract("impl Reader for Client {\n    fn read(&self) -> usize { 0 }\n}\n");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id.name, "<Client as Reader>::read");
        assert_eq!(items[0].signature, "fn read(&self) -> usize { 0 }");
    }

    #[test]
    fn impl_assoc_const_and_type_are_members() {
        let items = extract(concat!(
            "impl Iterator for Counter {\n",
            "    type Item = u32;\n",
            "    const LIMIT: u32 = 5;\n",
            "    fn next(&mut self) -> Option<u32> { None }\n",
            "}\n",
        ));
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].id.kind, Kind::AssocType);
        assert_eq!(items[0].id.name, "<Counter as Iterator>::Item");
        assert_eq!(items[0].signature, "type Item = u32;");
        assert_eq!(items[1].id.kind, Kind::Const);
        assert_eq!(items[1].signature, "const LIMIT: u32 = 5;");
        assert_eq!(items[2].id.kind, Kind::Method);
    }

    #[test]
    fn inherent_and_trait_methods_have_distinct_ids() {
        let items = extract(concat!(
            "impl Client {\n    pub fn read(&self) -> usize { 0 }\n}\n",
            "impl Reader for Client {\n    fn read(&self) -> usize { 0 }\n}\n",
        ));
        assert_eq!(items.len(), 2);
        assert_ne!(items[0].id, items[1].id);
        assert_eq!(items[0].id.name, "Client::read");
        assert_eq!(items[1].id.name, "<Client as Reader>::read");
    }

    #[test]
    fn an_inline_module_is_an_item_and_what_it_holds_are_its_members() {
        let items = extract(
            "mod inner {\n    pub struct S;\n    pub fn helper() -> u8 {\n        todo!()\n    }\n}\n",
        );
        assert_eq!(items.len(), 3);

        assert_eq!(items[0].id.kind, Kind::Module);
        assert_eq!(items[0].id.name, "inner");
        assert_eq!(items[0].signature, "mod inner {");
        assert_eq!(items[0].footer.as_deref(), Some("}"));
        assert_eq!(items[0].placement, Placement::TopLevel);
        assert_eq!(items[0].parent, None);

        assert_eq!(items[1].id.kind, Kind::Struct);
        assert_eq!(items[1].id.name, "inner::S");
        assert_eq!(items[1].signature, "pub struct S;");
        assert_eq!(items[1].placement, Placement::Body);
        assert_eq!(items[1].parent.as_deref(), Some("inner"));
        assert_eq!(items[1].line.0, 2);

        assert_eq!(items[2].id.kind, Kind::Function);
        assert_eq!(items[2].id.name, "inner::helper");
        assert_eq!(items[2].signature, "pub fn helper() -> u8 {");
        assert_eq!(items[2].footer.as_deref(), Some("}"));
        assert_eq!(items[2].parent.as_deref(), Some("inner"));
    }

    #[test]
    fn nested_modules_qualify_every_level() {
        let items = extract("mod a {\n    mod b {\n        pub struct S;\n    }\n}\n");
        let names: Vec<&str> = items.iter().map(|i| i.id.name.as_str()).collect();
        assert_eq!(names, vec!["a", "a::b", "a::b::S"]);
        assert_eq!(items[1].id.kind, Kind::Module);
        assert_eq!(items[1].signature, "mod b {");
        assert_eq!(items[1].footer.as_deref(), Some("}"));
        assert_eq!(items[1].placement, Placement::Body);
        assert_eq!(items[1].parent.as_deref(), Some("a"));
        assert_eq!(items[2].parent.as_deref(), Some("a::b"));
        assert_eq!(items[2].placement, Placement::Body);
    }

    #[test]
    fn a_module_items_keep_their_own_members() {
        let items = extract(concat!(
            "mod inner {\n",
            "    pub struct S {\n",
            "        x: u8,\n",
            "    }\n",
            "    impl S {\n",
            "        fn go(&self) {}\n",
            "    }\n",
            "}\n",
        ));
        let names: Vec<&str> = items.iter().map(|i| i.id.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["inner", "inner::S", "inner::S::x", "inner::S::go"]
        );
        assert_eq!(items[2].id.kind, Kind::Field);
        assert_eq!(items[2].signature, "x: u8,");
        assert_eq!(items[2].parent.as_deref(), Some("inner::S"));
        assert_eq!(items[2].placement, Placement::Body);
        assert_eq!(items[3].id.kind, Kind::Method);
        assert_eq!(items[3].parent.as_deref(), Some("inner::S"));
        assert_eq!(
            items[3].placement,
            Placement::Block(Block {
                header: "impl S {".into(),
                footer: "}".into(),
            })
        );
    }

    #[test]
    fn a_one_line_module_is_displayed_whole_and_holds_no_members() {
        let item = only("mod inner { pub struct S; }\n");
        assert_eq!(item.id.kind, Kind::Module);
        assert_eq!(item.signature, "mod inner { pub struct S; }");
        assert_eq!(item.footer, None);
        // Its shape covers the line, so editing what it holds reads as a
        // modification of the module rather than vanishing.
        assert_ne!(item.shape, "mod inner");
    }

    #[test]
    fn a_module_declaration_for_another_file_is_not_an_item() {
        let items = extract("mod foo;\npub fn f() {}\n");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id.name, "f");
    }

    #[test]
    fn module_items_hold_their_identity_when_unrelated_items_move() {
        let body = |value: &str| {
            format!(
                "mod inner {{\n    pub struct S {{\n        x: u8,\n    }}\n    pub fn f() -> u8 {{\n        {value}\n    }}\n}}\n"
            )
        };
        let base = extract(&body("0"));
        let head = extract(&format!("pub fn added() {{}}\n{}", body("1")));
        let module_items = |items: &[Item]| -> Vec<(String, Kind, String)> {
            items
                .iter()
                .filter(|i| i.id.name.starts_with("inner"))
                .map(|i| (i.id.name.clone(), i.id.kind, i.shape.clone()))
                .collect()
        };
        // Identical identity and shape: the extra top-level item and the
        // body edit moved nothing, so the diff sees no structural change.
        assert_eq!(module_items(&base), module_items(&head));
        assert_eq!(base.len(), 4);
        assert_eq!(head.len(), 5);
    }

    #[test]
    fn attributes_and_use_are_skipped() {
        let items = extract("use std::io;\n#[derive(Debug)]\npub struct Foo {\n    x: u8,\n}\n");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id.kind, Kind::Struct);
        assert_eq!(items[0].signature, "pub struct Foo {");
        assert_eq!(items[1].id.kind, Kind::Field);
    }

    #[test]
    fn mixed_file_preserves_source_order() {
        let items = extract(concat!(
            "pub struct Client;\n",
            "pub fn connect() -> Client { Client }\n",
            "impl Client {\n    pub fn close(self) {}\n}\n",
        ));
        let kinds: Vec<_> = items.iter().map(|i| i.id.kind).collect();
        assert_eq!(kinds, vec![Kind::Struct, Kind::Function, Kind::Method]);
    }

    #[test]
    fn empty_file_yields_empty_surface() {
        assert_eq!(extract("\n"), []);
    }

    #[test]
    fn items_carry_their_declaration_line() {
        let src = "pub struct S;\n\nimpl S {\n    pub fn m(&self) {}\n}\n";
        let items = extract(src);
        let lines: Vec<u32> = items.iter().map(|i| i.line.0).collect();
        // S on line 1; the method on line 4 inside the impl block.
        assert_eq!(lines, vec![1, 4]);
    }
    #[test]
    fn items_carry_type_refs_excluding_generics_and_self() {
        let items = extract(concat!(
            "pub struct Client<T> {\n    inner: T,\n    pool: Pool,\n}\n",
            "impl<T> Client<T> {\n    pub fn send(&self, m: Message) -> Result<Ack, SendError> { todo!() }\n}\n",
        ));
        // struct header: no refs (T is its own generic, own name excluded)
        assert_eq!(items[0].refs, []);
        // field `inner: T` — the generic is not a ref
        assert_eq!(items[1].refs, []);
        let pool: Vec<&str> = items[2].refs.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(pool, vec!["Pool"]);
        assert_eq!(items[2].parent.as_deref(), Some("Client"));
        let send: Vec<&str> = items[3].refs.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(send, vec!["Message", "Result", "Ack", "SendError"]);
        assert_eq!(items[3].parent.as_deref(), Some("Client"));
    }

    #[test]
    fn variants_and_trait_members_carry_parent() {
        let items = extract(concat!(
            "pub enum State {\n    Running(Handle),\n}\n",
            "pub trait Reader {\n    fn read(&self) -> Chunk;\n}\n",
        ));
        assert_eq!(items[1].parent.as_deref(), Some("State"));
        let variant_refs: Vec<&str> = items[1].refs.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(variant_refs, vec!["Handle"]);
        assert_eq!(items[3].parent.as_deref(), Some("Reader"));
        let method_refs: Vec<&str> = items[3].refs.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(method_refs, vec!["Chunk"]);
    }

    fn names(extraction: &Extraction) -> Vec<String> {
        extraction
            .surface
            .iter()
            .map(|item| item.id.name.clone())
            .collect()
    }

    #[test]
    fn test_items_are_in_the_surface_by_default() {
        let src = concat!(
            "#[test]\nfn works() {}\n",
            "#[cfg(test)]\nmod tests {\n    fn helper() {}\n}\n",
        );
        assert_eq!(extract(src).len(), 3);
    }

    #[test]
    fn without_tests_drops_a_cfg_test_module_and_what_it_holds() {
        let src = concat!(
            "pub fn connect() {}\n",
            "#[cfg(test)]\nmod tests {\n",
            "    use super::*;\n",
            "    struct Fixture;\n",
            "    #[test]\n    fn works() {}\n",
            "    mod nested {\n        #[tokio::test]\n        async fn inner() {}\n    }\n",
            "}\n",
        );
        let extraction = without_tests(src);
        assert_eq!(names(&extraction), vec!["connect"]);
        assert!(extraction.tests_excluded);
    }

    #[test]
    fn without_tests_drops_a_cfg_test_module_inside_a_real_one() {
        let src = concat!(
            "pub mod api {\n",
            "    pub fn connect() {}\n",
            "    #[cfg(test)]\n    mod tests {\n        #[test]\n        fn works() {}\n    }\n",
            "}\n",
        );
        let extraction = without_tests(src);
        assert_eq!(names(&extraction), vec!["api", "api::connect"]);
        assert!(extraction.tests_excluded);
    }

    #[test]
    fn without_tests_drops_each_test_attribute() {
        let src = concat!(
            "#[test]\nfn a() {}\n",
            "#[tokio::test]\nasync fn b() {}\n",
            "#[rstest]\nfn c() {}\n",
            "#[cfg(test)]\nfn d() {}\n",
            "pub fn kept() {}\n",
        );
        let extraction = without_tests(src);
        assert_eq!(names(&extraction), vec!["kept"]);
        assert!(extraction.tests_excluded);
    }

    #[test]
    fn without_tests_keeps_everything_else() {
        let src = concat!(
            "#[derive(Debug)]\npub struct Foo {\n    x: u8,\n}\n",
            "#[cfg(feature = \"serde\")]\nimpl Foo {\n    pub fn new() -> Self { Foo { x: 0 } }\n}\n",
            "mod inner {\n    pub fn helper() {}\n}\n",
        );
        let extraction = without_tests(src);
        assert_eq!(
            names(&extraction),
            vec!["Foo", "Foo::x", "Foo::new", "inner", "inner::helper"]
        );
        assert!(!extraction.tests_excluded);
    }

    #[test]
    fn without_tests_a_tests_directory_file_leaves_no_surface() {
        let src = "pub fn integrated() {}\n";
        let extraction = extract_with(
            "tests/integration.rs",
            src,
            ExtractOptions {
                include_tests: false,
            },
        );
        assert_eq!(names(&extraction), Vec::<String>::new());
        assert!(extraction.tests_excluded);
    }
}
