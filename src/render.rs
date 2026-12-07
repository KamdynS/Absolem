//! The plain-text frontend: renders a review to a writer. Pure — takes
//! `&mut impl Write` so tests render to a `Vec<u8>` and assert on the
//! bytes, and so the composition root can point it at stdout or a pipe.
//!
//! The lines and their indentation come from `layout`, the walk every
//! text frontend shares: each one is a source line as written, so what a
//! reader sees here is what the file says. Convention: `+` added, `-`
//! removed, `~` modified (with the base side on the line beneath), no
//! marker for unchanged context rows. A line that is structure rather
//! than a declaration — a brace, a `…` — carries context, or the block's
//! marker when the whole block appeared or vanished. Files are separated
//! by a blank line. The review is pre-filtered, so every `FileChange`
//! handed in renders.

use std::io::{self, Write};

use crate::core::{
    ChangeSet, Coverage, FileChange, FileChangeKind, ItemStatus, ItemView, Resolution, Tier,
};
use crate::git::RefRange;
use crate::layout::Marker;

/// What the text frontends say when a producer could not parse a changed
/// file. A parse failure is neither a change nor an untouched surface.
pub(crate) const UNPARSEABLE_NOTE: &str =
    "absolem could not parse this file; its API surface is unknown";

/// What a review compared and how, decided at the composition root
/// and handed to the frontends that report it.
pub(crate) struct ReviewMeta<'a> {
    /// The absolem release that produced the review.
    pub(crate) absolem: &'a str,
    pub(crate) range: &'a RefRange,
    pub(crate) tier: Tier,
    /// What resolution achieved; `None` when the review never attempted
    /// it, which is every frontend but JSON today.
    pub(crate) resolution: Option<Resolution>,
    pub(crate) coverage: Coverage,
}

pub(crate) fn render_review(
    out: &mut impl Write,
    review: &[FileChange],
    coverage: Coverage,
) -> io::Result<()> {
    // An empty review is a finding, not a failure. Say which one rather
    // than printing nothing.
    if review.is_empty() {
        return writeln!(out, "{}", empty_note(coverage));
    }
    for (i, file) in review.iter().enumerate() {
        if i > 0 {
            writeln!(out)?;
        }
        match &file.kind {
            FileChangeKind::Deleted(changeset) => {
                writeln!(out, "DELETED {}", file.path.display())?;
                render_blocks(out, changeset)?;
            }
            FileChangeKind::Changed(changeset) => {
                writeln!(out, "{}", file.path.display())?;
                render_blocks(out, changeset)?;
            }
            FileChangeKind::Unparseable => {
                writeln!(out, "UNPARSEABLE {}", file.path.display())?;
                writeln!(out, "  {UNPARSEABLE_NOTE}")?;
            }
        }
    }
    Ok(())
}

/// What an empty review means, shared by the text frontends: either no
/// supported file changed, or some did and their API shape held still.
/// A parse failure is an entry of its own, so an empty review rarely
/// carries one; say so rather than vouching for a surface it never read.
/// Test-only files are not a surface that held still, so when `--no-tests`
/// left the whole change out, say that instead.
pub(crate) fn empty_note(coverage: Coverage) -> String {
    if coverage.unparseable > 0 {
        let plural = if coverage.unparseable == 1 {
            "file"
        } else {
            "files"
        };
        return format!(
            "{} changed {plural} could not be parsed — the API surface is unknown.",
            coverage.unparseable
        );
    }
    if coverage.tests > 0 {
        let plural = if coverage.tests == 1 { "file" } else { "files" };
        if coverage.tests == coverage.analyzed {
            return format!(
                "Only test code changed — {} {plural} left out of the review (--no-tests).",
                coverage.tests
            );
        }
        return format!(
            "No structural changes — the API surface is untouched (test code in {} {plural} \
             left out by --no-tests).",
            coverage.tests
        );
    }
    match coverage {
        Coverage {
            analyzed: 0,
            skipped: 0,
            unparseable: 0,
            ..
        } => "No Go or Rust files changed.".to_owned(),
        Coverage {
            analyzed: 0,
            skipped,
            unparseable: 0,
            ..
        } => {
            let plural = if skipped == 1 { "file" } else { "files" };
            format!("No Go or Rust files changed ({skipped} other {plural} skipped).")
        }
        Coverage { .. } => "No structural changes — the API surface is untouched.".to_owned(),
    }
}

/// Changes counted by status, down every level of nesting.
#[derive(Default)]
struct Tally {
    added: usize,
    modified: usize,
    removed: usize,
}

impl Tally {
    fn add(&mut self, view: &ItemView) {
        match view.status {
            ItemStatus::Added => self.added += 1,
            ItemStatus::Modified { .. } => self.modified += 1,
            ItemStatus::Removed => self.removed += 1,
            ItemStatus::Unchanged => {}
        }
        for member in &view.members {
            self.add(member);
        }
    }
}

/// The review's one-line summary, `5 files · +12 ~3 -4`, shared by the
/// frontends' titles. A deleted file's items are tallied as removed.
pub(crate) fn summarize(review: &[FileChange]) -> String {
    let mut unparseable = 0;
    let mut tally = Tally::default();
    for file in review {
        let (FileChangeKind::Deleted(changeset) | FileChangeKind::Changed(changeset)) = &file.kind
        else {
            unparseable += 1;
            continue;
        };
        for block in &changeset.blocks {
            tally.add(block);
        }
    }
    let files = review.len();
    let plural = if files == 1 { "file" } else { "files" };
    let summary = format!(
        "{files} {plural} · +{} ~{} -{}",
        tally.added, tally.modified, tally.removed
    );
    if unparseable == 0 {
        summary
    } else {
        format!("{summary} · {unparseable} unparseable")
    }
}

fn render_blocks(out: &mut impl Write, changeset: &ChangeSet) -> io::Result<()> {
    for line in crate::layout::lines(changeset) {
        let pad = " ".repeat(line.indent);
        match line.marker {
            Marker::Blank => writeln!(out)?,
            Marker::Added => writeln!(out, "{pad}+ {}", line.text)?,
            Marker::Removed => writeln!(out, "{pad}- {}", line.text)?,
            Marker::Modified => writeln!(out, "{pad}~ {}", line.text)?,
            Marker::Unchanged => writeln!(out, "{pad}  {}", line.text)?,
            Marker::Before if line.lead => writeln!(out, "{pad}    was: {}", line.text)?,
            Marker::Before => writeln!(out, "{pad}        {}", line.text)?,
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::item::{Item, ItemId, Kind, Line, Placement};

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

    fn leaf(status: ItemStatus, name: &str, kind: Kind, sig: &str) -> ItemView {
        ItemView {
            status,
            item: item(name, kind, sig),
            members: Vec::new(),
        }
    }

    fn added(name: &str, sig: &str) -> ItemView {
        leaf(ItemStatus::Added, name, Kind::Function, sig)
    }

    fn changed(path: &str, blocks: Vec<ItemView>) -> FileChange {
        FileChange {
            path: PathBuf::from(path),
            kind: FileChangeKind::Changed(ChangeSet { blocks }),
        }
    }

    fn render(review: &[FileChange]) -> String {
        render_covering(
            review,
            Coverage {
                analyzed: review.len().max(1),
                skipped: 0,
                unparseable: 0,
                tests: 0,
            },
        )
    }

    fn render_covering(review: &[FileChange], coverage: Coverage) -> String {
        let mut buf = Vec::new();
        render_review(&mut buf, review, coverage).unwrap();
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn empty_review_says_the_surface_is_untouched() {
        assert_eq!(
            render(&[]),
            "No structural changes — the API surface is untouched.\n"
        );
    }

    #[test]
    fn empty_review_with_nothing_analyzed_counts_the_skipped_files() {
        let only_skipped = |skipped| Coverage {
            analyzed: 0,
            skipped,
            unparseable: 0,
            tests: 0,
        };
        assert_eq!(
            render_covering(&[], only_skipped(3)),
            "No Go or Rust files changed (3 other files skipped).\n"
        );
        assert_eq!(
            render_covering(&[], only_skipped(1)),
            "No Go or Rust files changed (1 other file skipped).\n"
        );
        assert_eq!(
            render_covering(&[], only_skipped(0)),
            "No Go or Rust files changed.\n"
        );
    }

    #[test]
    fn empty_review_says_when_the_change_was_only_tests() {
        let only_tests = Coverage {
            analyzed: 2,
            skipped: 0,
            unparseable: 0,
            tests: 2,
        };
        assert_eq!(
            render_covering(&[], only_tests),
            "Only test code changed — 2 files left out of the review (--no-tests).\n"
        );
        // A real file also changed and its surface held still.
        let mixed = Coverage {
            tests: 1,
            ..only_tests
        };
        assert_eq!(
            render_covering(&[], mixed),
            "No structural changes — the API surface is untouched (test code in 1 file left \
             out by --no-tests).\n"
        );
    }

    #[test]
    fn deleted_prints_marker_over_removed_items() {
        let review = vec![FileChange {
            path: PathBuf::from("foo.go"),
            kind: FileChangeKind::Deleted(ChangeSet {
                blocks: vec![leaf(ItemStatus::Removed, "F", Kind::Function, "func F()")],
            }),
        }];
        assert_eq!(render(&review), "DELETED foo.go\n  - func F()\n");
    }

    #[test]
    fn leaf_blocks_render_tight() {
        let review = vec![changed(
            "a.go",
            vec![
                added("A", "func A()"),
                leaf(
                    ItemStatus::Modified {
                        before: Box::new(item("B", Kind::Function, "func B()")),
                    },
                    "B",
                    Kind::Function,
                    "func B(x int)",
                ),
                leaf(ItemStatus::Removed, "C", Kind::Function, "func C()"),
            ],
        )];
        assert_eq!(
            render(&review),
            concat!(
                "a.go\n",
                "  + func A()\n",
                "  ~ func B(x int)\n",
                "      was: func B()\n",
                "  - func C()\n",
            )
        );
    }

    #[test]
    fn a_composite_renders_whole_with_the_braces_the_source_writes() {
        let mut field = leaf(ItemStatus::Added, "Kind::Field", Kind::Variant, "Field,");
        field.item.placement = crate::item::Placement::Body;
        let mut block = ItemView {
            status: ItemStatus::Unchanged,
            item: item("Kind", Kind::Enum, "pub enum Kind {"),
            members: vec![
                {
                    let mut context = leaf(
                        ItemStatus::Unchanged,
                        "Kind::Function",
                        Kind::Variant,
                        "Function,",
                    );
                    context.item.placement = crate::item::Placement::Body;
                    context
                },
                field,
            ],
        };
        block.item.footer = Some("}".into());
        let review = vec![changed(
            "item.rs",
            vec![added("f", "fn f()"), block, added("g", "fn g()")],
        )];
        assert_eq!(
            render(&review),
            concat!(
                "item.rs\n",
                "  + fn f()\n",
                "\n",
                "    pub enum Kind {\n",
                "        Function,\n",
                "      + Field,\n",
                "    }\n",
                "\n",
                "  + fn g()\n",
            )
        );
    }

    #[test]
    fn unparseable_file_is_named_not_called_untouched() {
        let review = vec![FileChange {
            path: PathBuf::from("broken.go"),
            kind: FileChangeKind::Unparseable,
        }];
        assert_eq!(
            render(&review),
            "UNPARSEABLE broken.go\n  absolem could not parse this file; its API surface is unknown\n"
        );
    }

    #[test]
    fn summary_counts_members_nested_inside_a_module() {
        let mut field = leaf(ItemStatus::Added, "inner::S::x", Kind::Field, "x: u8,");
        field.item.placement = Placement::Body;
        let mut block = leaf(ItemStatus::Added, "inner", Kind::Module, "mod inner {");
        let mut s = leaf(
            ItemStatus::Added,
            "inner::S",
            Kind::Struct,
            "pub struct S {",
        );
        s.members = vec![field];
        block.members = vec![s];
        let review = vec![changed("a.rs", vec![block])];
        assert_eq!(summarize(&review), "1 file · +3 ~0 -0");
    }

    #[test]
    fn summary_counts_an_unparseable_file() {
        let review = vec![
            changed("a.go", vec![added("A", "func A()")]),
            FileChange {
                path: PathBuf::from("broken.go"),
                kind: FileChangeKind::Unparseable,
            },
        ];
        assert_eq!(summarize(&review), "2 files · +1 ~0 -0 · 1 unparseable");
    }

    #[test]
    fn files_separated_by_blank_line() {
        let review = vec![
            changed("a.go", vec![added("A", "func A()")]),
            FileChange {
                path: PathBuf::from("b.go"),
                kind: FileChangeKind::Deleted(ChangeSet::default()),
            },
        ];
        assert_eq!(render(&review), "a.go\n  + func A()\n\nDELETED b.go\n");
    }
}
