//! The markdown frontend: renders a review as a ready-to-post CI
//! comment. Pure — takes `&mut impl Write` like the other text
//! frontends, and the range it reports as data in `ReviewMeta`.
//!
//! The comment opens with a hidden `<!-- absolem -->` marker so a CI
//! job can find and update its previous comment, then a header with the
//! range and change counts. Each file is a bold heading over a
//! diff-language code fence, so GitHub/GitLab color added lines green
//! and removed lines red; a long fence folds under `<details>`. A
//! modified item renders as a remove/add pair — the diff idiom readers
//! already know — and unchanged context rows carry the leading space of
//! a diff context line. Lines come from `layout`, the walk every text
//! frontend shares, so the fence holds the source's own lines: braces,
//! `impl` headers, and a `…` where a body was elided. Files that would
//! push the comment past GitHub's size limit are dropped with a visible
//! note.

use std::io::{self, Write};

use crate::core::{ChangeSet, FileChange, FileChangeKind};
use crate::layout::Marker;
use crate::render::{ReviewMeta, UNPARSEABLE_NOTE, empty_note, summarize};

/// Lets a CI job find the comment it posted last time.
const MARKER: &str = "<!-- absolem -->";
/// GitHub rejects longer comments; GitLab allows more.
const COMMENT_LIMIT: usize = 65_536;
/// Room held back for the truncation note.
const NOTE_RESERVE: usize = 256;
/// Fences longer than this many lines fold under `<details>`.
const FOLD_LINES: usize = 20;

pub(crate) fn render_markdown(
    out: &mut impl Write,
    review: &[FileChange],
    meta: &ReviewMeta<'_>,
) -> io::Result<()> {
    render_within(out, review, meta, COMMENT_LIMIT)
}

/// Renders whole files in order while they fit in `limit` bytes; bytes
/// bound characters from above, so the comment stays under the limit.
fn render_within(
    out: &mut impl Write,
    review: &[FileChange],
    meta: &ReviewMeta<'_>,
    limit: usize,
) -> io::Result<()> {
    let range = code_span(&meta.range.to_string());
    let mut head = Vec::new();
    writeln!(head, "{MARKER}")?;
    writeln!(head, "### absolem — shape of the change")?;
    writeln!(head)?;
    if review.is_empty() {
        writeln!(head, "{range}")?;
        writeln!(head)?;
        writeln!(head, "_{}_", empty_note(meta.coverage))?;
        return out.write_all(&head);
    }
    writeln!(head, "{range} · {}", summarize(review))?;
    let budget = limit.saturating_sub(head.len() + NOTE_RESERVE);
    let mut body = Vec::new();
    let mut shown = 0;
    for file in review {
        let mut section = Vec::new();
        render_file(&mut section, file)?;
        if body.len() + section.len() > budget {
            break;
        }
        body.append(&mut section);
        shown += 1;
    }
    out.write_all(&head)?;
    out.write_all(&body)?;
    let omitted = review.len() - shown;
    if omitted > 0 {
        writeln!(out)?;
        writeln!(
            out,
            "> **Truncated:** {omitted} of {} files not shown, to stay under GitHub's \
             65,536-character comment limit. Run absolem locally for the full review.",
            review.len()
        )?;
    }
    Ok(())
}

fn render_file(out: &mut impl Write, file: &FileChange) -> io::Result<()> {
    let path = file.path.display().to_string();
    writeln!(out)?;
    let (changeset, suffix) = match &file.kind {
        FileChangeKind::Deleted(changeset) => (changeset, " — deleted"),
        FileChangeKind::Changed(changeset) => (changeset, ""),
        FileChangeKind::Unparseable => {
            return writeln!(out, "**{}** — {UNPARSEABLE_NOTE}", code_span(&path));
        }
    };
    if changeset.is_empty() {
        return writeln!(out, "**{}**{suffix}", code_span(&path));
    }
    let mut fence = Vec::new();
    render_fence(&mut fence, changeset)?;
    let lines = fence.split(|&b| b == b'\n').count().saturating_sub(3);
    if lines > FOLD_LINES {
        writeln!(out, "<details>")?;
        writeln!(
            out,
            "<summary><b><code>{}</code></b>{suffix} · {lines} lines</summary>",
            html_escape(&path)
        )?;
        writeln!(out)?;
        out.write_all(&fence)?;
        writeln!(out)?;
        writeln!(out, "</details>")
    } else {
        writeln!(out, "**{}**{suffix}", code_span(&path))?;
        writeln!(out)?;
        out.write_all(&fence)
    }
}

/// A code span that shows `text` literally: its delimiter is one
/// backtick longer than any run inside, padded when `text` touches the
/// edge with a backtick or space (`CommonMark` strips one pad per side).
fn code_span(text: &str) -> String {
    let (mut longest, mut run) = (0, 0);
    for c in text.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let ticks = "`".repeat(longest + 1);
    let edges = ['`', ' '];
    let pad = if text.starts_with(edges) || text.ends_with(edges) {
        " "
    } else {
        ""
    };
    format!("{ticks}{pad}{text}{pad}{ticks}")
}

/// Text inside the `<summary>` HTML, where markdown is not parsed.
fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn render_fence(out: &mut impl Write, changeset: &ChangeSet) -> io::Result<()> {
    writeln!(out, "```diff")?;
    let rows = crate::layout::lines(changeset);
    let mut i = 0;
    while i < rows.len() {
        let row = &rows[i];
        match row.view {
            // A modified item reads as a real hunk: base side first, then
            // the head side, each line carrying its own marker.
            Some(view) if row.lead && !row.before && view.status.is_changed() => {
                let mut end = i;
                while end < rows.len() && rows[end].view.is_some_and(|v| std::ptr::eq(v, view)) {
                    end += 1;
                }
                for side in [true, false] {
                    for line in rows[i..end].iter().filter(|line| line.before == side) {
                        write_row(out, line)?;
                    }
                }
                i = end;
            }
            _ => {
                write_row(out, row)?;
                i += 1;
            }
        }
    }
    writeln!(out, "```")
}

/// One row inside the fence: the diff marker column (`+`, `-`, or the
/// context space), a space, the indent, and the line as written.
fn write_row(out: &mut impl Write, row: &crate::layout::Line<'_>) -> io::Result<()> {
    let indent = " ".repeat(row.indent);
    match row.marker {
        Marker::Blank => writeln!(out),
        Marker::Added | Marker::Modified => writeln!(out, "+ {indent}{}", row.text),
        Marker::Removed | Marker::Before => writeln!(out, "- {indent}{}", row.text),
        Marker::Unchanged => writeln!(out, "  {indent}{}", row.text),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::core::{Coverage, ItemStatus, ItemView, Tier};
    use crate::git::{DiffMode, RefRange, Rev};
    use crate::item::{Item, ItemId, Kind, Line, Placement};

    fn item(name: &str, sig: &str) -> Item {
        Item {
            id: ItemId {
                path: PathBuf::from("f.go"),
                kind: Kind::Function,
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

    fn leaf(status: ItemStatus, name: &str, sig: &str) -> ItemView {
        ItemView {
            status,
            item: item(name, sig),
            members: Vec::new(),
        }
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
        render_limited(review, coverage, COMMENT_LIMIT)
    }

    fn render_limited(review: &[FileChange], coverage: Coverage, limit: usize) -> String {
        let range = RefRange {
            base: "main".into(),
            head: Rev::Ref("feat".into()),
            mode: DiffMode::MergeBase,
        };
        let meta = ReviewMeta {
            absolem: "9.9.9",
            range: &range,
            tier: Tier::Syntactic,
            resolution: None,
            coverage,
        };
        let mut buf = Vec::new();
        render_within(&mut buf, review, &meta, limit).unwrap();
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn empty_review_says_so() {
        assert_eq!(
            render(&[]),
            "<!-- absolem -->\n### absolem — shape of the change\n\n`main...feat`\n\n_No structural changes — the API surface is untouched._\n"
        );
    }

    #[test]
    fn empty_review_with_nothing_analyzed_counts_the_skipped_files() {
        let coverage = Coverage {
            analyzed: 0,
            skipped: 2,
            unparseable: 0,
            tests: 0,
        };
        assert_eq!(
            render_covering(&[], coverage),
            "<!-- absolem -->\n### absolem — shape of the change\n\n`main...feat`\n\n_No Go or Rust files changed (2 other files skipped)._\n"
        );
    }

    /// A member the source writes inside its parent's braces.
    fn member(status: ItemStatus, name: &str, signature: &str) -> ItemView {
        let mut view = leaf(status, name, signature);
        view.item.placement = Placement::Body;
        view
    }

    /// A composite with the block its source writes.
    fn composite(status: ItemStatus, header: &str, members: Vec<ItemView>) -> ItemView {
        let mut view = leaf(status, header, header);
        view.item.footer = Some("}".into());
        view.members = members;
        view
    }

    #[test]
    fn leaf_changes_render_as_diff_lines() {
        let review = vec![changed(
            "a.go",
            vec![
                leaf(ItemStatus::Added, "A", "func A() {}"),
                leaf(
                    ItemStatus::Modified {
                        before: Box::new(item("B", "func B() {}")),
                    },
                    "B",
                    "func B(x int) {}",
                ),
                leaf(ItemStatus::Removed, "C", "func C() {}"),
            ],
        )];
        assert_eq!(
            render(&review),
            concat!(
                "<!-- absolem -->\n",
                "### absolem — shape of the change\n",
                "\n",
                "`main...feat` · 1 file · +1 ~1 -1\n",
                "\n",
                "**`a.go`**\n",
                "\n",
                "```diff\n",
                "+   func A() {}\n",
                "-   func B() {}\n",
                "+   func B(x int) {}\n",
                "-   func C() {}\n",
                "```\n",
            )
        );
    }

    #[test]
    fn composite_renders_with_its_braces_and_context_rows() {
        let block = composite(
            ItemStatus::Unchanged,
            "pub enum Kind {",
            vec![
                member(ItemStatus::Unchanged, "Kind::Function", "Function,"),
                member(ItemStatus::Added, "Kind::Field", "Field,"),
            ],
        );
        let review = vec![changed(
            "item.rs",
            vec![leaf(ItemStatus::Added, "f", "fn f()"), block],
        )];
        assert_eq!(
            render(&review),
            concat!(
                "<!-- absolem -->\n",
                "### absolem — shape of the change\n",
                "\n",
                "`main...feat` · 1 file · +2 ~0 -0\n",
                "\n",
                "**`item.rs`**\n",
                "\n",
                "```diff\n",
                "+   fn f()\n",
                "\n",
                "    pub enum Kind {\n",
                "        Function,\n",
                "+       Field,\n",
                "    }\n",
                "```\n",
            )
        );
    }

    #[test]
    fn removed_composite_fences_its_members_as_removals() {
        let block = composite(
            ItemStatus::Removed,
            "type Client struct {",
            vec![member(ItemStatus::Removed, "Client.timeout", "timeout int")],
        );
        let review = vec![changed("client.go", vec![block])];
        assert_eq!(
            render(&review),
            concat!(
                "<!-- absolem -->\n",
                "### absolem — shape of the change\n",
                "\n",
                "`main...feat` · 1 file · +0 ~0 -2\n",
                "\n",
                "**`client.go`**\n",
                "\n",
                "```diff\n",
                "-   type Client struct {\n",
                "-       timeout int\n",
                "-   }\n",
                "```\n",
            )
        );
    }

    #[test]
    fn a_method_written_outside_its_type_fences_at_the_top_level() {
        let mut method = leaf(
            ItemStatus::Removed,
            "Client.Close",
            "func (c Client) Close() error",
        );
        method.item.placement = Placement::TopLevel;
        let block = composite(
            ItemStatus::Removed,
            "type Client struct {",
            vec![
                member(ItemStatus::Removed, "Client.timeout", "timeout int"),
                method,
            ],
        );
        let review = vec![changed("client.go", vec![block])];
        assert_eq!(
            render(&review),
            concat!(
                "<!-- absolem -->\n",
                "### absolem — shape of the change\n",
                "\n",
                "`main...feat` · 1 file · +0 ~0 -3\n",
                "\n",
                "**`client.go`**\n",
                "\n",
                "```diff\n",
                "-   type Client struct {\n",
                "-       timeout int\n",
                "-   }\n",
                "\n",
                "-   func (c Client) Close() error\n",
                "```\n",
            )
        );
    }

    #[test]
    fn fence_opening_on_a_composite_has_no_blank_line() {
        let block = composite(
            ItemStatus::Unchanged,
            "type T struct {",
            vec![member(ItemStatus::Added, "T.X", "X int")],
        );
        let review = vec![changed("t.go", vec![block])];
        assert!(
            render(&review).contains("```diff\n    type T struct {\n+       X int\n    }\n```\n")
        );
    }

    #[test]
    fn deleted_file_fences_its_removed_items() {
        let review = vec![
            changed("a.go", vec![leaf(ItemStatus::Added, "A", "func A() {}")]),
            FileChange {
                path: PathBuf::from("gone.go"),
                kind: FileChangeKind::Deleted(ChangeSet {
                    blocks: vec![leaf(ItemStatus::Removed, "G", "func G() {}")],
                }),
            },
            FileChange {
                path: PathBuf::from("empty.go"),
                kind: FileChangeKind::Deleted(ChangeSet::default()),
            },
        ];
        assert_eq!(
            render(&review),
            concat!(
                "<!-- absolem -->\n",
                "### absolem — shape of the change\n",
                "\n",
                "`main...feat` · 3 files · +1 ~0 -1\n",
                "\n",
                "**`a.go`**\n",
                "\n",
                "```diff\n",
                "+   func A() {}\n",
                "```\n",
                "\n",
                "**`gone.go`** — deleted\n",
                "\n",
                "```diff\n",
                "-   func G() {}\n",
                "```\n",
                "\n",
                "**`empty.go`** — deleted\n",
            )
        );
    }

    fn leaves(n: usize) -> Vec<ItemView> {
        (0..n)
            .map(|i| leaf(ItemStatus::Added, "F", &format!("func F{i}(x int) error")))
            .collect()
    }

    #[test]
    fn unparseable_file_renders_as_a_note() {
        let review = vec![FileChange {
            path: PathBuf::from("broken.go"),
            kind: FileChangeKind::Unparseable,
        }];
        assert_eq!(
            render(&review),
            "<!-- absolem -->\n### absolem — shape of the change\n\n`main...feat` · 1 file · +0 ~0 -0 · 1 unparseable\n\n**`broken.go`** — absolem could not parse this file; its API surface is unknown\n"
        );
    }

    #[test]
    fn comment_opens_with_the_upsert_marker() {
        let review = vec![changed("a.go", leaves(1))];
        assert!(render(&review).starts_with("<!-- absolem -->\n### absolem"));
        assert!(render(&[]).starts_with("<!-- absolem -->\n### absolem"));
    }

    #[test]
    fn long_fences_fold_under_details() {
        let review = vec![
            changed("short.go", leaves(FOLD_LINES)),
            changed("long.go", leaves(FOLD_LINES + 1)),
        ];
        let out = render(&review);
        assert!(out.contains("\n**`short.go`**\n\n```diff\n"));
        assert!(out.contains(
            "\n<details>\n<summary><b><code>long.go</code></b> · 21 lines</summary>\n\n```diff\n"
        ));
        assert!(out.ends_with("```\n\n</details>\n"));
    }

    #[test]
    fn huge_review_truncates_under_githubs_limit() {
        let review: Vec<_> = (0..3000)
            .map(|i| changed(&format!("pkg/file{i}.go"), leaves(1)))
            .collect();
        let out = render(&review);
        assert!(out.chars().count() <= COMMENT_LIMIT);
        assert!(out.contains("· 3000 files · +3000 ~0 -0\n"));
        let shown = out.matches("```diff").count();
        assert!(shown > 0 && shown < 3000);
        assert!(out.ends_with(&format!(
            "> **Truncated:** {} of 3000 files not shown, to stay under GitHub's \
             65,536-character comment limit. Run absolem locally for the full review.\n",
            3000 - shown
        )));
    }

    #[test]
    fn truncation_drops_the_file_that_crosses_the_limit() {
        let review = vec![changed("a.go", leaves(1)), changed("b.go", leaves(1))];
        let coverage = Coverage {
            analyzed: 2,
            skipped: 0,
            unparseable: 0,
            tests: 0,
        };
        let full = render_covering(&review, coverage);
        let fits = render_limited(&review, coverage, full.len() + NOTE_RESERVE);
        assert_eq!(fits, full);
        let over = render_limited(&review, coverage, full.len() + NOTE_RESERVE - 1);
        assert!(over.contains("**`a.go`**") && !over.contains("**`b.go`**"));
        assert!(over.contains("> **Truncated:** 1 of 2 files not shown"));
    }

    #[test]
    fn paths_render_literally() {
        assert_eq!(code_span("a_*b*<i>.go"), "`a_*b*<i>.go`");
        assert_eq!(code_span("x`y``z.go"), "```x`y``z.go```");
        assert_eq!(code_span("`q.go"), "`` `q.go ``");
        assert_eq!(code_span(" s.go"), "`  s.go `");
        let review = vec![changed("<a&b>.go", leaves(FOLD_LINES + 1))];
        assert!(render(&review).contains("<code>&lt;a&amp;b&gt;.go</code>"));
    }
}
