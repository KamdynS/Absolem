//! Tree-sitter-based extraction of top-level Go items.
//!
//! Walks the root node's direct children. Each item's `signature` is the
//! declaration as the file writes it: whole source lines, sliced by byte
//! range, never regenerated. A body written on later lines is elided and
//! the line that closes it carried in `footer`; one written on the
//! declaration's own line is displayed with it. Struct and interface
//! members are one `Item` each, placed inside their parent's braces.
//! `const` and `var` declarations are split per-spec so each identifier
//! becomes its own `Item` with a stable id; this is what lets the diff
//! distinguish "added a const" from "modified a const" when the file is
//! reordered.

use std::path::Path;

use tree_sitter::{Node, Parser};

use crate::item::{Item, ItemId, Kind, Line, Placement, TypeRef};
use crate::producer::{
    Declaration, ExtractOptions, Extraction, Producer, ProducerError, declaration, parse_clean,
    position, shape, spans_lines,
};
use crate::surface::Surface;

/// Go's predeclared identifiers — never worth a `TypeRef`.
const GO_PREDECLARED: &[&str] = &[
    "any",
    "bool",
    "byte",
    "comparable",
    "complex64",
    "complex128",
    "error",
    "float32",
    "float64",
    "int",
    "int8",
    "int16",
    "int32",
    "int64",
    "rune",
    "string",
    "uint",
    "uint8",
    "uint16",
    "uint32",
    "uint64",
    "uintptr",
];

/// Collects the type names a declaration references — `type_identifier`
/// and whole `qualified_type` nodes — in source order, deduped, skipping
/// predeclared identifiers, `exclude`d names (the item's own type), and
/// everything at or past `cut` (the body). Each reference carries where
/// the source writes it, so a resolver can ask about that position.
fn collect_refs(
    node: Node<'_>,
    source: &str,
    cut: Option<usize>,
    exclude: &[&str],
) -> Vec<TypeRef> {
    let mut exclude = exclude.to_vec();
    exclude.extend(type_param_names(node, source));
    let mut out: Vec<TypeRef> = Vec::new();
    let mut push = |node: Node<'_>, at: Node<'_>| {
        let text = &source[node.byte_range()];
        if GO_PREDECLARED.contains(&text) || exclude.contains(&text) {
            return;
        }
        if out.iter().all(|r| r.name != text) {
            out.push(TypeRef::displayed(text, position(at)));
        }
    };
    collect_refs_into(node, cut, &mut push);
    out
}

fn collect_refs_into(
    node: Node<'_>,
    cut: Option<usize>,
    push: &mut impl FnMut(Node<'_>, Node<'_>),
) {
    if cut.is_some_and(|c| node.start_byte() >= c) {
        return;
    }
    match node.kind() {
        // A qualified type (`io.Reader`) is kept whole, not descended.
        // Its position is the type name's, not the package qualifier's:
        // `io` resolves to an import, `Reader` to the type.
        "qualified_type" => {
            push(node, node.child_by_field_name("name").unwrap_or(node));
            return;
        }
        "type_identifier" => {
            push(node, node);
            return;
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_refs_into(child, cut, push);
    }
}

/// The type parameters a declaration introduces (`T`, or `K, V`). They
/// are parameters of the item, not references to API types a diff cares
/// about, and a language server will not resolve them to a definition.
fn type_param_names<'a>(node: Node<'_>, source: &'a str) -> Vec<&'a str> {
    let Some(params) = node.child_by_field_name("type_parameters") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut cursor = params.walk();
    for declaration in params.named_children(&mut cursor) {
        if declaration.kind() != "type_parameter_declaration" {
            continue;
        }
        let mut names = declaration.walk();
        for name in declaration.children_by_field_name("name", &mut names) {
            out.push(&source[name.byte_range()]);
        }
    }
    out
}

pub(crate) struct GoProducer {
    parser: Parser,
}

impl GoProducer {
    pub(crate) fn new() -> Result<Self, ProducerError> {
        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_go::LANGUAGE.into())?;
        Ok(Self { parser })
    }
}

impl Producer for GoProducer {
    fn extract(
        &mut self,
        path: &Path,
        source: &str,
        options: ExtractOptions,
    ) -> Result<Extraction, ProducerError> {
        // A `_test.go` file is test code whole, so there is nothing to
        // parse: the file leaves the review with its tests.
        if !options.include_tests && is_test_file(path) {
            return Ok(Extraction::tests_only());
        }
        let tree = parse_clean(&mut self.parser, source)?;
        let root = tree.root_node();
        let mut surface = Surface::new();
        let mut tests_excluded = false;
        let mut cursor = root.walk();
        for child in root.children(&mut cursor) {
            // Go's test entry points are top-level functions, so the
            // whole rule lives on this edge of the walk.
            if !options.include_tests && is_test_function(child, source) {
                tests_excluded = true;
                continue;
            }
            extract_into(child, source, path, &mut surface);
        }
        Ok(Extraction {
            surface,
            tests_excluded,
        })
    }
}

/// Whether the file is Go's own test file, by the `_test.go` suffix.
fn is_test_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with("_test.go"))
}

/// Go's test entry point prefixes, with the parameter type each one
/// takes. An `Example` takes no parameters and no results.
const TEST_ENTRY_POINTS: [(&str, Option<&str>); 4] = [
    ("Test", Some("*testing.T")),
    ("Benchmark", Some("*testing.B")),
    ("Fuzz", Some("*testing.F")),
    ("Example", None),
];

/// Whether a declaration is a test entry point: an entry-point prefix
/// followed by nothing or by a name that does not start with a lowercase
/// letter — `Testify` is a function, not a test — declared with the
/// signature the `testing` package runs.
fn is_test_function(node: Node<'_>, source: &str) -> bool {
    if node.kind() != "function_declaration" {
        return false;
    }
    let Some(name) = name_field(node, source) else {
        return false;
    };
    let Some(entry) = TEST_ENTRY_POINTS
        .iter()
        .find(|(prefix, _)| is_entry_point(name, prefix))
    else {
        return false;
    };
    let params = parameter_types(node, source);
    entry.1.map_or_else(
        || params.is_empty() && node.child_by_field_name("result").is_none(),
        |wanted| params == [wanted],
    )
}

/// `Test` + nothing or a capitalised name, per `go test`'s own rule.
fn is_entry_point(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|rest| !rest.starts_with(|c: char| c.is_lowercase()))
}

/// The type each parameter declares, as the file spells it.
fn parameter_types<'a>(node: Node<'a>, source: &'a str) -> Vec<&'a str> {
    let Some(params) = node.child_by_field_name("parameters") else {
        return Vec::new();
    };
    let mut types = Vec::new();
    let mut cursor = params.walk();
    for param in params.named_children(&mut cursor) {
        if param.kind() != "parameter_declaration" {
            continue;
        }
        if let Some(ty) = param.child_by_field_name("type") {
            types.push(&source[ty.byte_range()]);
        }
    }
    types
}

fn extract_into(node: Node<'_>, source: &str, path: &Path, out: &mut Surface) {
    // Node kinds are strings defined by the vendored grammar; the
    // tree-sitter bindings generate no Rust enum for them, so string
    // matching is the supported dispatch form.
    match node.kind() {
        "function_declaration" => {
            if let Some(name) = name_field(node, source) {
                push_item(
                    node,
                    source,
                    path,
                    Kind::Function,
                    name.into(),
                    None,
                    &[],
                    out,
                );
            }
        }
        "method_declaration" => {
            let receiver = node
                .child_by_field_name("receiver")
                .and_then(|r| receiver_type_name(r, source));
            if let (Some(method), Some(receiver)) = (name_field(node, source), receiver) {
                // The receiver type is the parent, not a reference.
                push_item(
                    node,
                    source,
                    path,
                    Kind::Method,
                    format!("{receiver}.{method}"),
                    Some(receiver),
                    &[receiver],
                    out,
                );
            }
        }
        "type_declaration" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if matches!(child.kind(), "type_spec" | "type_alias") {
                    emit_type_spec(child, source, path, out);
                }
            }
        }
        "const_declaration" => emit_value_specs(node, source, path, Kind::Const, out),
        "var_declaration" => emit_value_specs(node, source, path, Kind::Var, out),
        // Skipped: `package_clause`, `import_declaration`, `comment`,
        // and `ERROR` nodes. None contribute API shape.
        _ => {}
    }
}

/// Pushes one declaration written at the file's top level. A Go method
/// lands here too: it hangs off its receiver type for review purposes,
/// but the source writes it outside the type.
#[allow(clippy::too_many_arguments)]
fn push_item(
    node: Node<'_>,
    source: &str,
    path: &Path,
    kind: Kind,
    name: String,
    parent: Option<&str>,
    exclude: &[&str],
    out: &mut Surface,
) {
    let elided = node.child_by_field_name("body");
    let declaration = declaration(source, node, elided);
    let cut = cut(&declaration, elided);
    out.push(Item {
        id: ItemId {
            path: path.to_path_buf(),
            kind,
            name,
        },
        signature: declaration.text,
        shape: shape(source, node, elided.map(|body| body.start_byte())),
        line: start_line(node),
        parent: parent.map(str::to_owned),
        refs: collect_refs(node, source, cut, exclude),
        placement: Placement::TopLevel,
        footer: declaration.footer,
    });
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

fn name_field<'a>(node: Node<'a>, source: &'a str) -> Option<&'a str> {
    node.child_by_field_name("name")
        .map(|n| &source[n.byte_range()])
}

/// Method ids are `Receiver.Method`; the receiver is the type name with
/// `*` stripped so `func (c *Client) X()` and `func (c Client) X()`
/// collide as one id. Go's rules forbid both existing simultaneously,
/// so this is safe.
fn receiver_type_name<'a>(receiver: Node<'a>, source: &'a str) -> Option<&'a str> {
    let mut cursor = receiver.walk();
    for param in receiver.children(&mut cursor) {
        if param.kind() != "parameter_declaration" {
            continue;
        }
        let ty = param.child_by_field_name("type")?;
        return Some(unwrap_pointer(ty, source));
    }
    None
}

fn unwrap_pointer<'a>(ty: Node<'a>, source: &'a str) -> &'a str {
    if ty.kind() == "pointer_type"
        && let Some(inner) = ty.named_child(0)
    {
        return &source[inner.byte_range()];
    }
    &source[ty.byte_range()]
}

/// Emits the item for one `type_spec` / `type_alias`, then — for a struct
/// or interface written across lines — one item per member, so a member
/// change diffs to exactly that member.
fn emit_type_spec(spec: Node<'_>, source: &str, path: &Path, out: &mut Surface) {
    let Some(name_node) = spec.child_by_field_name("name") else {
        return;
    };
    let name = &source[name_node.byte_range()];
    let Some(ty_node) = spec.child_by_field_name("type") else {
        return;
    };
    let is_alias = spec.kind() == "type_alias";
    let params = type_param_names(spec, source);
    let mut excludes = vec![name];
    excludes.extend(params.iter().copied());
    let (kind, refs) = match ty_node.kind() {
        // Headers of composites carry no refs; their members do.
        "struct_type" => (Kind::Struct, Vec::new()),
        "interface_type" => (Kind::Interface, Vec::new()),
        _ => {
            let kind = if is_alias {
                Kind::TypeAlias
            } else {
                Kind::Type
            };
            (kind, collect_refs(ty_node, source, None, &excludes))
        }
    };
    let elided = matches!(ty_node.kind(), "struct_type" | "interface_type").then_some(ty_node);
    let declaration = declaration(source, spec, elided);
    let shape = shape(source, spec, elided.map(|ty| ty.start_byte()));
    out.push(Item {
        id: ItemId {
            path: path.to_path_buf(),
            kind,
            name: name.into(),
        },
        signature: declaration.text,
        shape,
        line: start_line(spec),
        parent: None,
        refs,
        placement: Placement::TopLevel,
        footer: declaration.footer,
    });
    if !spans_lines(ty_node) {
        return;
    }
    match ty_node.kind() {
        "struct_type" => emit_struct_fields(ty_node, source, path, name, &params, out),
        "interface_type" => emit_interface_members(ty_node, source, path, name, &params, out),
        _ => {}
    }
}

/// One `Item` per `field_declaration`, named `Struct.field`. Multi-name
/// fields (`a, b int`) collapse to one item keyed by the first name, like
/// multi-name const/var specs. Embedded fields are keyed by their type
/// text (pointer stripped) and read as the line the source writes.
fn emit_struct_fields(
    struct_ty: Node<'_>,
    source: &str,
    path: &Path,
    parent: &str,
    params: &[&str],
    out: &mut Surface,
) {
    let Some(list) = struct_ty.named_child(0) else {
        return;
    };
    let mut cursor = list.walk();
    for field in list.named_children(&mut cursor) {
        if field.kind() != "field_declaration" {
            continue;
        }
        let mut name_cursor = field.walk();
        let mut names = field.children_by_field_name("name", &mut name_cursor);
        let name = if let Some(first) = names.next() {
            source[first.byte_range()].to_owned()
        } else {
            // No name field: an embedded type.
            let Some(ty) = field.child_by_field_name("type") else {
                continue;
            };
            unwrap_pointer(ty, source).to_owned()
        };
        push_member(field, source, path, parent, &name, params, Kind::Field, out);
    }
}

/// One `Item` per interface member: `method_elem`s keyed by method name,
/// embedded interfaces and type constraints (`type_elem`) by their type
/// text.
fn emit_interface_members(
    iface_ty: Node<'_>,
    source: &str,
    path: &Path,
    parent: &str,
    params: &[&str],
    out: &mut Surface,
) {
    let mut cursor = iface_ty.walk();
    for member in iface_ty.named_children(&mut cursor) {
        let name = match member.kind() {
            "method_elem" => {
                let Some(method) = name_field(member, source) else {
                    continue;
                };
                method.to_owned()
            }
            "type_elem" => {
                let Some(ty) = member
                    .child_by_field_name("type")
                    .or_else(|| member.named_child(0))
                else {
                    continue;
                };
                unwrap_pointer(ty, source).to_owned()
            }
            _ => continue,
        };
        push_member(
            member,
            source,
            path,
            parent,
            &name,
            params,
            Kind::InterfaceMethod,
            out,
        );
    }
}

/// Pushes one member written inside its composite's braces, with the
/// line the source writes as its declaration.
#[allow(clippy::too_many_arguments)]
fn push_member(
    node: Node<'_>,
    source: &str,
    path: &Path,
    parent: &str,
    name: &str,
    params: &[&str],
    kind: Kind,
    out: &mut Surface,
) {
    let declaration = declaration(source, node, None);
    let mut exclude = vec![parent];
    exclude.extend(params.iter().copied());
    out.push(Item {
        id: ItemId {
            path: path.to_path_buf(),
            kind,
            name: format!("{parent}.{name}"),
        },
        signature: declaration.text,
        shape: shape(source, node, None),
        line: start_line(node),
        parent: Some(parent.to_owned()),
        refs: collect_refs(node, source, None, &exclude),
        placement: Placement::Body,
        footer: declaration.footer,
    });
}

/// Splits `const (...)` / `var (...)` into one `Item` per spec, each
/// keyed by its first identifier. Multi-name specs like
/// `const A, B = 1, 2` collapse to one item under `A` — splitting those
/// further is a refinement we'll make if real diffs demand it.
fn emit_value_specs(node: Node<'_>, source: &str, path: &Path, kind: Kind, out: &mut Surface) {
    let target_spec = match kind {
        Kind::Const => "const_spec",
        Kind::Var => "var_spec",
        _ => return,
    };
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() != target_spec {
            continue;
        }
        let Some(name) = first_spec_name(child, source) else {
            continue;
        };
        let declaration = declaration(source, child, child.child_by_field_name("value"));
        out.push(Item {
            id: ItemId {
                path: path.to_path_buf(),
                kind,
                name: name.into(),
            },
            signature: declaration.text,
            shape: shape(source, child, None),
            line: start_line(child),
            parent: None,
            refs: collect_refs(child, source, None, &[]),
            placement: Placement::TopLevel,
            footer: declaration.footer,
        });
    }
}

fn first_spec_name<'a>(spec: Node<'_>, source: &'a str) -> Option<&'a str> {
    let mut cursor = spec.walk();
    for child in spec.children(&mut cursor) {
        if child.kind() == "identifier" {
            return Some(&source[child.byte_range()]);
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
        items(&extract_with("f.go", source, ExtractOptions::all()))
    }

    fn without_tests(source: &str) -> Extraction {
        extract_with(
            "f.go",
            source,
            ExtractOptions {
                include_tests: false,
            },
        )
    }

    fn extract_with(path: &str, source: &str, options: ExtractOptions) -> Extraction {
        let mut p = GoProducer::new().unwrap();
        p.extract(&PathBuf::from(path), source, options).unwrap()
    }

    fn items(extraction: &Extraction) -> Vec<Item> {
        extraction.surface.iter().cloned().collect()
    }

    fn names(extraction: &Extraction) -> Vec<String> {
        extraction
            .surface
            .iter()
            .map(|item| item.id.name.clone())
            .collect()
    }

    #[test]
    fn syntax_errors_are_a_parse_failure_not_an_empty_surface() {
        let mut p = GoProducer::new().unwrap();
        assert!(matches!(
            p.extract(
                &PathBuf::from("f.go"),
                "package foo\n\nfunc Broken( {\n",
                ExtractOptions::all()
            ),
            Err(ProducerError::Parse)
        ));
    }

    #[test]
    fn function_strips_body() {
        let src = "package foo\n\nfunc Connect(addr string) Client {\n    return Client{}\n}\n";
        let items = extract(src);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id.kind, Kind::Function);
        assert_eq!(items[0].id.name, "Connect");
        assert_eq!(items[0].signature, "func Connect(addr string) Client {");
        assert_eq!(items[0].footer.as_deref(), Some("}"));
        assert_eq!(items[0].placement, Placement::TopLevel);
    }

    #[test]
    fn method_strips_body_keeps_receiver() {
        let src = "package foo\n\nfunc (c *Client) Close() error {\n    return nil\n}\n";
        let items = extract(src);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id.kind, Kind::Method);
        assert_eq!(items[0].id.name, "Client.Close");
        assert_eq!(items[0].signature, "func (c *Client) Close() error {");
        assert_eq!(items[0].parent.as_deref(), Some("Client"));
    }

    #[test]
    fn method_id_collapses_value_and_pointer_receiver() {
        let pointer = extract("package foo\nfunc (c *Client) Close() error { return nil }");
        let value = extract("package foo\nfunc (c Client) Close() error { return nil }");
        assert_eq!(pointer[0].id, value[0].id);
    }

    #[test]
    fn methods_on_different_types_have_distinct_ids() {
        let src = "package foo\nfunc (c *Client) Close() error { return nil }\nfunc (s *Server) Close() error { return nil }\n";
        let items = extract(src);
        assert_eq!(items.len(), 2);
        assert_ne!(items[0].id, items[1].id);
        assert_eq!(items[0].id.name, "Client.Close");
        assert_eq!(items[1].id.name, "Server.Close");
    }

    #[test]
    fn struct_emits_header_then_one_item_per_field() {
        let src = "package foo\n\ntype Client struct {\n    timeout int\n    retries int\n}\n";
        let items = extract(src);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].id.kind, Kind::Struct);
        assert_eq!(items[0].id.name, "Client");
        assert_eq!(items[0].signature, "type Client struct {");
        assert_eq!(items[0].footer.as_deref(), Some("}"));
        assert_eq!(items[1].id.kind, Kind::Field);
        assert_eq!(items[1].id.name, "Client.timeout");
        assert_eq!(items[1].signature, "timeout int");
        assert_eq!(items[1].placement, Placement::Body);
        assert_eq!(items[2].id.name, "Client.retries");
        assert_eq!(items[2].line.0, 5);
    }

    #[test]
    fn multi_name_field_collapses_to_first_name() {
        let src = "package foo\n\ntype P struct {\n    x, y float64\n}\n";
        let items = extract(src);
        assert_eq!(items.len(), 2);
        assert_eq!(items[1].id.name, "P.x");
        assert_eq!(items[1].signature, "x, y float64");
    }

    #[test]
    fn field_tag_is_part_of_the_shape() {
        let src = "package foo\n\ntype U struct {\n    Name string `json:\"name\"`\n}\n";
        let items = extract(src);
        assert_eq!(items[1].signature, "Name string `json:\"name\"`");
    }

    #[test]
    fn embedded_field_reads_embeds_and_strips_pointer() {
        let src = "package foo\n\ntype Client struct {\n    *Base\n    io.Reader\n}\n";
        let items = extract(src);
        assert_eq!(items.len(), 3);
        assert_eq!(items[1].id.kind, Kind::Field);
        assert_eq!(items[1].id.name, "Client.Base");
        assert_eq!(items[1].signature, "*Base");
        assert_eq!(items[2].id.name, "Client.io.Reader");
        assert_eq!(items[2].signature, "io.Reader");
    }

    #[test]
    fn interface_emits_header_then_one_item_per_method() {
        let src = "package foo\n\ntype Reader interface {\n    Read(p []byte) (int, error)\n    Close() error\n}\n";
        let items = extract(src);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].id.kind, Kind::Interface);
        assert_eq!(items[0].signature, "type Reader interface {");
        assert_eq!(items[1].id.kind, Kind::InterfaceMethod);
        assert_eq!(items[1].id.name, "Reader.Read");
        assert_eq!(items[1].signature, "Read(p []byte) (int, error)");
        assert_eq!(items[2].id.name, "Reader.Close");
        assert_eq!(items[2].signature, "Close() error");
    }

    #[test]
    fn embedded_interface_reads_embeds() {
        let src = "package foo\n\ntype ReadCloser interface {\n    Reader\n    io.Closer\n}\n";
        let items = extract(src);
        assert_eq!(items.len(), 3);
        assert_eq!(items[1].id.kind, Kind::InterfaceMethod);
        assert_eq!(items[1].id.name, "ReadCloser.Reader");
        assert_eq!(items[1].signature, "Reader");
        assert_eq!(items[2].id.name, "ReadCloser.io.Closer");
        assert_eq!(items[2].signature, "io.Closer");
    }

    #[test]
    fn empty_struct_and_interface_emit_no_members() {
        let src = "package foo\n\ntype S struct{}\n\ntype I interface{}\n";
        let items = extract(src);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id.kind, Kind::Struct);
        assert_eq!(items[1].id.kind, Kind::Interface);
    }

    #[test]
    fn type_alias_uses_equals_kind_alias() {
        let src = "package foo\n\ntype Name = string\n";
        let items = extract(src);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id.kind, Kind::TypeAlias);
        assert_eq!(items[0].signature, "type Name = string");
    }

    #[test]
    fn named_type_uses_kind_type() {
        let src = "package foo\n\ntype UserId string\n";
        let items = extract(src);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id.kind, Kind::Type);
        assert_eq!(items[0].signature, "type UserId string");
    }

    #[test]
    fn grouped_type_block_yields_each_spec() {
        let src = "package foo\n\ntype (\n    Client struct{}\n    Reader interface{}\n)\n";
        let items = extract(src);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id.kind, Kind::Struct);
        assert_eq!(items[1].id.kind, Kind::Interface);
    }

    #[test]
    fn const_block_splits_per_spec() {
        let src = "package foo\n\nconst (\n    A = 1\n    B = 2\n)\n";
        let items = extract(src);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id.kind, Kind::Const);
        assert_eq!(items[0].id.name, "A");
        assert_eq!(items[0].signature, "A = 1");
        assert_eq!(items[1].id.name, "B");
    }

    #[test]
    fn single_var_emits_one_item() {
        let src = "package foo\n\nvar Default Client = Client{timeout: 30}\n";
        let items = extract(src);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id.kind, Kind::Var);
        assert_eq!(items[0].id.name, "Default");
    }

    #[test]
    fn mixed_file_preserves_source_order() {
        let src = "package foo\n\ntype Client struct{}\n\nfunc Connect() Client {\n    return Client{}\n}\n\nfunc (c *Client) Close() error {\n    return nil\n}\n";
        let items = extract(src);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].id.kind, Kind::Struct);
        assert_eq!(items[1].id.kind, Kind::Function);
        assert_eq!(items[2].id.kind, Kind::Method);
    }

    #[test]
    fn empty_file_yields_empty_surface() {
        let items = extract("package foo\n");
        assert_eq!(items, []);
    }

    #[test]
    fn items_carry_their_declaration_line() {
        let src = "package foo\n\nfunc A() {}\n\nconst (\n    X = 1\n    Y = 2\n)\n";
        let items = extract(src);
        let lines: Vec<u32> = items.iter().map(|i| i.line.0).collect();
        // A on line 3; X and Y on their own spec lines inside the block.
        assert_eq!(lines, vec![3, 6, 7]);
    }
    #[test]
    fn items_carry_type_refs() {
        let src = "package foo\n\nfunc Connect(addr string, cfg Config) (*Client, error) {\n    return nil, nil\n}\n";
        let items = extract(src);
        let refs: Vec<&str> = items[0].refs.iter().map(|r| r.name.as_str()).collect();
        // string and error are predeclared; Config and Client are refs.
        assert_eq!(refs, vec!["Config", "Client"]);
    }

    #[test]
    fn a_qualified_reference_keeps_its_name_and_points_at_the_type() {
        let src = "package foo\n\nfunc F(r io.Reader) {}\n";
        let items = extract(src);
        assert_eq!(items[0].refs[0].name, "io.Reader");
        // `io` is the qualifier; `Reader` is the type a resolver asks about.
        assert_eq!(
            items[0].refs[0].at,
            crate::item::Position {
                line: 3,
                column: 13
            }
        );
    }

    #[test]
    fn type_parameters_are_not_references() {
        let src = concat!(
            "package foo\n",
            "type Box[T any] struct {\n    Value T\n}\n",
            "func Wrap[T any](v T) Box[T] { return Box[T]{Value: v} }\n",
        );
        let items = extract(src);
        let names: Vec<&str> = items.iter().map(|i| i.id.name.as_str()).collect();
        assert_eq!(names, vec!["Box", "Box.Value", "Wrap"]);
        // Neither the field nor the function references its own `T`; the
        // only edge left is the concrete `Box`.
        assert_eq!(items[1].refs, []);
        let refs: Vec<&str> = items[2].refs.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(refs, vec!["Box"]);
    }

    #[test]
    fn members_and_methods_carry_parent_but_not_self_ref() {
        let src = concat!(
            "package foo\n",
            "type Client struct {\n    conn net.Conn\n}\n",
            "func (c *Client) Send(m Message) error { return nil }\n",
        );
        let items = extract(src);
        // items: struct header, field, method
        assert_eq!(items[0].parent, None);
        assert_eq!(items[1].parent.as_deref(), Some("Client"));
        let field_refs: Vec<&str> = items[1].refs.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(field_refs, vec!["net.Conn"]);
        assert_eq!(items[2].parent.as_deref(), Some("Client"));
        let method_refs: Vec<&str> = items[2].refs.iter().map(|r| r.name.as_str()).collect();
        // The receiver type is the parent, not a reference.
        assert_eq!(method_refs, vec!["Message"]);
    }

    #[test]
    fn test_entry_points_are_in_the_surface_by_default() {
        let src = concat!(
            "package foo\n",
            "func TestFoo(t *testing.T) {}\n",
            "func Example() {}\n",
        );
        assert_eq!(extract(src).len(), 2);
    }

    #[test]
    fn without_tests_drops_each_kind_of_test_entry_point() {
        let src = concat!(
            "package foo\n",
            "func TestFoo(t *testing.T) {}\n",
            "func BenchmarkFoo(b *testing.B) {}\n",
            "func FuzzFoo(f *testing.F) {}\n",
            "func ExampleFoo() {\n\t// Output:\n}\n",
            "func Example() {}\n",
            "func Connect() {}\n",
        );
        let extraction = without_tests(src);
        assert_eq!(names(&extraction), vec!["Connect"]);
        assert!(extraction.tests_excluded);
    }

    #[test]
    fn without_tests_keeps_functions_that_only_look_like_tests() {
        // `go test` runs none of these: a lowercase suffix, the wrong
        // signature, or a test-shaped name on a parameterless function.
        let src = concat!(
            "package foo\n",
            "func Testify() {}\n",
            "func Test(x int) {}\n",
            "func ExampleWithArg(t *testing.T) {}\n",
            "func Testing() {}\n",
        );
        let extraction = without_tests(src);
        assert_eq!(
            names(&extraction),
            vec!["Testify", "Test", "ExampleWithArg", "Testing"]
        );
        assert!(!extraction.tests_excluded);
    }

    #[test]
    fn without_tests_drops_an_example_with_its_suffix() {
        // `ExampleFoo_suffix` is one example among several for `Foo`; the
        // capitalised name after the prefix is what `go test` matches.
        let src = "package foo\nfunc ExampleFoo_suffix() {}\n";
        assert_eq!(names(&without_tests(src)), Vec::<String>::new());
    }

    #[test]
    fn without_tests_a_test_file_leaves_no_surface() {
        let src = "package foo\n\ntype helper struct{}\n\nfunc TestFoo(t *testing.T) {}\n";
        let extraction = extract_with(
            "client_test.go",
            src,
            ExtractOptions {
                include_tests: false,
            },
        );
        assert_eq!(names(&extraction), Vec::<String>::new());
        assert!(extraction.tests_excluded);
    }

    #[test]
    fn without_tests_a_file_without_tests_is_untouched() {
        let extraction = without_tests("package foo\n\nfunc Connect() {}\n");
        assert_eq!(names(&extraction), vec!["Connect"]);
        assert!(!extraction.tests_excluded);
    }
}
