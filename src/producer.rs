//! Language producers: turn source text into a `Surface`, dispatched by
//! file extension. Adding a language is a new `Producer` impl plus one
//! entry in `Registry::with_defaults` — grammar (data), not a new binary.

use std::collections::HashMap;
use std::path::Path;

use tree_sitter::{Node, Parser, Tree};

use crate::item::Position;
use crate::surface::Surface;

pub(crate) mod go;
pub(crate) mod rust;

#[derive(Debug, thiserror::Error)]
pub(crate) enum ProducerError {
    #[error("tree-sitter language load failed")]
    LanguageLoad(#[from] tree_sitter::LanguageError),
    #[error("tree-sitter returned no tree")]
    NoTree,
    #[error("tree-sitter could not parse the file")]
    Parse,
}

/// Parses `source`, rejecting a tree that carries syntax errors. A tree
/// with `ERROR` or missing nodes yields a surface with gaps a diff cannot
/// tell from removals, so the file is reported as unparseable instead of
/// being trusted.
pub(crate) fn parse_clean(parser: &mut Parser, source: &str) -> Result<Tree, ProducerError> {
    let tree = parser.parse(source, None).ok_or(ProducerError::NoTree)?;
    if tree.root_node().has_error() {
        return Err(ProducerError::Parse);
    }
    Ok(tree)
}

/// What extraction leaves out of a surface, decided at the composition
/// root from the CLI. The option changes which items a ref's surface
/// holds; the diff, the IR, and the frontends stay as they were.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ExtractOptions {
    /// Whether test code belongs in the surface.
    pub(crate) include_tests: bool,
}

impl ExtractOptions {
    /// Today's behaviour: a surface holds everything the file declares,
    /// tests included.
    pub(crate) const fn all() -> Self {
        Self {
            include_tests: true,
        }
    }
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self::all()
    }
}

/// One extraction's result: the surface, and whether test code was left
/// out of it. The composition root needs the second fact to say an empty
/// review is empty because the change was tests, not because the surface
/// held still.
pub(crate) struct Extraction {
    pub(crate) surface: Surface,
    pub(crate) tests_excluded: bool,
}

impl Extraction {
    /// A side with no content to extract: the missing side of an added
    /// or deleted file.
    pub(crate) fn missing() -> Self {
        Self {
            surface: Surface::new(),
            tests_excluded: false,
        }
    }

    /// A file that is test code whole, so nothing of it belongs to the
    /// surface.
    pub(crate) fn tests_only() -> Self {
        Self {
            surface: Surface::new(),
            tests_excluded: true,
        }
    }
}

/// A syntactic producer for one language: parses source at a path into the
/// structural `Surface`. Object-safe so a heterogeneous `Registry` can hold
/// producers for different languages behind one extraction path.
pub(crate) trait Producer {
    fn extract(
        &mut self,
        path: &Path,
        source: &str,
        options: ExtractOptions,
    ) -> Result<Extraction, ProducerError>;
}

/// Maps a file extension to the producer that handles it. The one place
/// `dyn` is warranted: Surfaces from different languages flow through a
/// single path, chosen by the file's extension.
pub(crate) struct Registry {
    by_extension: HashMap<&'static str, Box<dyn Producer>>,
}

impl Registry {
    /// Builds the registry of languages absolem ships today.
    pub(crate) fn with_defaults() -> Result<Self, ProducerError> {
        let mut by_extension: HashMap<&'static str, Box<dyn Producer>> = HashMap::new();
        by_extension.insert("go", Box::new(go::GoProducer::new()?));
        by_extension.insert("rs", Box::new(rust::RustProducer::new()?));
        Ok(Self { by_extension })
    }

    /// Whether any producer claims this path — i.e. it's a source file in a
    /// language we extract. Lets the composition root drop unrelated files
    /// (and unrelated deletions) before diffing.
    pub(crate) fn supports(&self, path: &Path) -> bool {
        extension(path).is_some_and(|ext| self.by_extension.contains_key(ext))
    }

    /// The producer for this path, if any.
    pub(crate) fn for_path(&mut self, path: &Path) -> Option<&mut (dyn Producer + 'static)> {
        let ext = extension(path)?;
        self.by_extension.get_mut(ext).map(Box::as_mut)
    }
}

fn extension(path: &Path) -> Option<&str> {
    path.extension().and_then(|ext| ext.to_str())
}

/// A declaration sliced from the source, verbatim: the lines as written,
/// and the line that closes the block the declaration opens when its
/// contents are elided.
pub(crate) struct Declaration {
    pub(crate) text: String,
    pub(crate) footer: Option<String>,
}

/// Slices the declaration `node` writes. `elidable` is the node whose
/// contents a review elides — a body or an initializer. When that node
/// starts and ends on the same line the whole declaration is `node`'s
/// own lines: a one-line body is asked to fit, not elided. Otherwise the
/// declaration runs through the line that opens the block and `footer`
/// is the line that closes it, with the contents in between elided.
///
/// A body that spans lines but holds nothing meaningful (`{` and `}`
/// alone) is not elided either: eliding it would claim content the
/// source does not have.
pub(crate) fn declaration(source: &str, node: Node<'_>, elidable: Option<Node<'_>>) -> Declaration {
    let whole = Declaration {
        text: dedent(
            &source[line_start(source, node.start_byte())
                ..line_end(source, node.end_byte().saturating_sub(1))],
        ),
        footer: None,
    };
    let Some(elidable) = elidable else {
        return whole;
    };
    let open = line_end(source, elidable.start_byte());
    let close = line_start(source, elidable.end_byte().saturating_sub(1));
    if close <= open || source[open..close].trim().is_empty() {
        return whole;
    }
    Declaration {
        text: dedent(&source[line_start(source, node.start_byte())..open]),
        footer: Some(closing_line(source, elidable)),
    }
}

/// The byte where the line holding `byte` starts.
fn line_start(source: &str, byte: usize) -> usize {
    let byte = byte.min(source.len());
    source[..byte].rfind('\n').map_or(0, |at| at + 1)
}

/// The byte where the line holding `byte` ends (exclusive, before the
/// newline).
fn line_end(source: &str, byte: usize) -> usize {
    let byte = byte.min(source.len());
    source[byte..]
        .find('\n')
        .map_or(source.len(), |at| byte + at)
}

/// `text` with the first line's indentation removed from every line, and
/// trailing whitespace trimmed per line. Continuation lines keep what
/// indentation they had beyond it, so a wrapped declaration still reads
/// as wrapped.
fn dedent(text: &str) -> String {
    let mut lines = text.split('\n');
    let first = lines.next().unwrap_or_default();
    let indent = first.len() - first.trim_start_matches([' ', '\t']).len();
    let prefix = &first[..indent];
    let mut out: Vec<&str> = Vec::new();
    for (i, line) in std::iter::once(first).chain(lines).enumerate() {
        let body = if i == 0 {
            line.trim_start()
        } else {
            line.strip_prefix(prefix)
                .unwrap_or_else(|| line.trim_start())
        };
        out.push(body.trim_end());
    }
    while out.last().is_some_and(|line| line.is_empty()) {
        out.pop();
    }
    out.join("\n")
}

/// The declaration's shape: its text up to `cut` (a body or
/// initializer), whitespace collapsed, trailing delimiters trimmed. Two
/// items are the same shape when these match, so a body edit never reads
/// as a structural change — even when the body shares a line with the
/// declaration and therefore appears in `signature`.
pub(crate) fn shape(source: &str, node: Node<'_>, cut: Option<usize>) -> String {
    let end = cut
        .unwrap_or_else(|| node.end_byte())
        .max(node.start_byte());
    let collapsed = source[node.start_byte()..end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    collapsed
        .trim_end_matches(|c: char| matches!(c, ';' | ',' | '=' | '{') || c.is_whitespace())
        .to_owned()
}

/// Whether a node's contents are written across more than one line —
/// the producers' test for "there are members on their own lines to
/// extract" and "a body can be elided".
pub(crate) fn spans_lines(node: Node<'_>) -> bool {
    node.start_position().row != node.end_position().row
}

/// Where a node starts, as the IR records a reference's position.
pub(crate) fn position(node: Node<'_>) -> Position {
    let start = node.start_position();
    Position {
        line: u32::try_from(start.row + 1).unwrap_or(u32::MAX),
        column: u32::try_from(start.column + 1).unwrap_or(u32::MAX),
    }
}

/// The line a node ends on, as written, trimmed. Used for the line that
/// closes a block.
pub(crate) fn closing_line(source: &str, node: Node<'_>) -> String {
    let last = node.end_byte().saturating_sub(1);
    source[line_start(source, last)..line_end(source, last)]
        .trim()
        .to_owned()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn dispatches_by_extension() {
        let mut registry = Registry::with_defaults().unwrap();
        assert!(registry.supports(Path::new("a/b/main.go")));
        assert!(registry.supports(Path::new("src/lib.rs")));
        assert!(!registry.supports(Path::new("README.md")));
        assert!(!registry.supports(Path::new("Makefile")));

        assert!(registry.for_path(Path::new("x.go")).is_some());
        assert!(registry.for_path(Path::new("x.rs")).is_some());
        assert!(registry.for_path(Path::new("x.py")).is_none());
    }

    #[test]
    fn each_producer_extracts_its_own_language() {
        let mut registry = Registry::with_defaults().unwrap();
        let go = registry
            .for_path(Path::new("f.go"))
            .unwrap()
            .extract(
                Path::new("f.go"),
                "package p\nfunc F() {}\n",
                ExtractOptions::all(),
            )
            .unwrap();
        assert_eq!(go.surface.iter().count(), 1);

        let rust = registry
            .for_path(Path::new("f.rs"))
            .unwrap()
            .extract(Path::new("f.rs"), "pub fn f() {}\n", ExtractOptions::all())
            .unwrap();
        assert_eq!(rust.surface.iter().count(), 1);
    }
}
