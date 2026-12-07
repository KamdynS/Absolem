//! The plain-text frontend: renders a review to a writer. Pure — takes
//! `&mut impl Write` so tests render to a `Vec<u8>` and assert on the
//! bytes, and so the composition root can point it at stdout or a pipe.
//!
//! Convention: `+` added, `-` removed, `~` modified (with the new
//! signature on the same line and the old one indented beneath),
//! no marker for unchanged context rows. Members are indented under
//! their block header; a block with members is set off as its own
//! paragraph. Files are separated by a blank line. The review is
//! pre-filtered, so every `FileChange` handed in renders.

use std::io::{self, Write};

use crate::core::{ChangeSet, Coverage, FileChange, FileChangeKind, ItemStatus, ItemView, Tier};
use crate::git::RefRange;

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
    match coverage {
        Coverage {
            analyzed: 0,
            skipped: 0,
            unparseable: 0,
        } => "No Go or Rust files changed.".to_owned(),
        Coverage {
            analyzed: 0,
            skipped,
            unparseable: 0,
        } => {
            let plural = if skipped == 1 { "file" } else { "files" };
            format!("No Go or Rust files changed ({skipped} other {plural} skipped).")
        }
        Coverage { .. } => "No structural changes — the API surface is untouched.".to_owned(),
    }
}

/// The review's one-line summary, `5 files · +12 ~3 -4`, shared by the
/// frontends' titles. A deleted file's items are tallied as removed.
pub(crate) fn summarize(review: &[FileChange]) -> String {
    let (mut added, mut modified, mut removed) = (0usize, 0usize, 0usize);
    let mut unparseable = 0;
    let mut tally = |view: &ItemView| match view.status {
        ItemStatus::Added => added += 1,
        ItemStatus::Modified { .. } => modified += 1,
        ItemStatus::Removed => removed += 1,
        ItemStatus::Unchanged => {}
    };
    for file in review {
        let (FileChangeKind::Deleted(changeset) | FileChangeKind::Changed(changeset)) = &file.kind
        else {
            unparseable += 1;
            continue;
        };
        for block in &changeset.blocks {
            tally(block);
            for member in &block.members {
                tally(member);
            }
        }
    }
    let files = review.len();
    let plural = if files == 1 { "file" } else { "files" };
    let summary = format!("{files} {plural} · +{added} ~{modified} -{removed}");
    if unparseable == 0 {
        summary
    } else {
        format!("{summary} · {unparseable} unparseable")
    }
}

fn render_blocks(out: &mut impl Write, changeset: &ChangeSet) -> io::Result<()> {
    let mut prev_was_composite = false;
    for block in &changeset.blocks {
        let composite = !block.members.is_empty();
        // Composites are paragraphs: air above and below, so a run of
        // leaf rows stays tight but a struct/enum block stands apart.
        if composite || prev_was_composite {
            writeln!(out)?;
        }
        render_row(out, block, 2)?;
        for member in &block.members {
            render_row(out, member, 6)?;
        }
        prev_was_composite = composite;
    }
    Ok(())
}

/// One item row at the given indent: a status marker (or none, for
/// context rows) and the signature, with a modified row's old signature
/// beneath.
fn render_row(out: &mut impl Write, view: &ItemView, indent: usize) -> io::Result<()> {
    let pad = " ".repeat(indent);
    match &view.status {
        ItemStatus::Added => writeln!(out, "{pad}+ {}", view.item.signature),
        ItemStatus::Removed => writeln!(out, "{pad}- {}", view.item.signature),
        ItemStatus::Modified { before } => {
            writeln!(out, "{pad}~ {}", view.item.signature)?;
            writeln!(out, "{pad}    was: {}", before.signature)
        }
        ItemStatus::Unchanged => writeln!(out, "{pad}  {}", view.item.signature),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::item::{Item, ItemId, Kind, Line};

    fn item(name: &str, kind: Kind, sig: &str) -> Item {
        Item {
            id: ItemId {
                path: PathBuf::from("f.go"),
                kind,
                name: name.into(),
            },
            signature: sig.into(),
            line: Line(1),
            parent: None,
            refs: Vec::new(),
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
                        before: item("B", Kind::Function, "func B()"),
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
    fn composite_renders_whole_as_a_paragraph() {
        let members = vec![
            leaf(
                ItemStatus::Unchanged,
                "Kind::Function",
                Kind::Variant,
                "Kind::Function",
            ),
            leaf(
                ItemStatus::Added,
                "Kind::Field",
                Kind::Variant,
                "Kind::Field",
            ),
            leaf(
                ItemStatus::Removed,
                "Kind::Gone",
                Kind::Variant,
                "Kind::Gone",
            ),
        ];
        let block = ItemView {
            status: ItemStatus::Unchanged,
            item: item("Kind", Kind::Enum, "pub enum Kind"),
            members,
        };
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
                "    pub enum Kind\n",
                "        Kind::Function\n",
                "      + Kind::Field\n",
                "      - Kind::Gone\n",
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
