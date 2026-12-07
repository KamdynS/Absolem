//! The JSON frontend: serializes a review for machine consumers such
//! as editor plugins. Pure — takes `&mut impl Write` like the
//! plain-text frontend.
//!
//! The IR types stay serde-free; this frontend maps them to
//! `serde_json::Value` by hand so the pure core keeps zero dependencies.
//! The document carries a `version` so consumers can detect shape drift,
//! plus review metadata (range, absolem version, tier, coverage) the
//! composition root passes in as data. The schema and its
//! compatibility promise are documented in `docs/JSON.md`.

use std::io::{self, Write};

use serde_json::{Value, json};

use crate::core::{FileChange, FileChangeKind, ItemStatus, ItemView, Resolution};
use crate::git::{DiffMode, RefRange, Rev};
use crate::render::ReviewMeta;

/// Bump when the emitted shape changes incompatibly (see `docs/JSON.md`).
const SCHEMA_VERSION: u32 = 3;

pub(crate) fn render_json(
    out: &mut impl Write,
    review: &[FileChange],
    meta: &ReviewMeta<'_>,
) -> io::Result<()> {
    let files: Vec<Value> = review.iter().filter_map(file_json).collect();
    let unparseable: Vec<String> = review
        .iter()
        .filter(|file| matches!(&file.kind, FileChangeKind::Unparseable))
        .map(|file| file.path.display().to_string())
        .collect();
    let mut doc = json!({
        "version": SCHEMA_VERSION,
        "absolem": meta.absolem,
        "tier": meta.tier.as_str(),
        "range": range_json(meta.range),
        "analyzed": meta.coverage.analyzed,
        "skipped": meta.coverage.skipped,
        "unparseable": unparseable,
        "files": files,
    });
    // Present only when `--no-tests` left test-only files out, so a run
    // without the flag writes what it wrote before this existed.
    if meta.coverage.tests > 0
        && let Some(map) = doc.as_object_mut()
    {
        map.insert("tests_excluded".to_owned(), json!(meta.coverage.tests));
    }
    // Present only when resolution was attempted and a server answered:
    // a run with no language server writes what it wrote before this
    // existed, and `tier` alone says which fidelity it achieved.
    if let Some(resolution) = &meta.resolution
        && let Some(map) = doc.as_object_mut()
    {
        map.insert("resolution".to_owned(), resolution_json(resolution));
    }
    serde_json::to_writer(&mut *out, &doc).map_err(io::Error::other)?;
    writeln!(out)
}

/// How much of the review's reference graph resolved, and — when the
/// tier is syntactic — why. `reason` is a stable word, never a server's
/// prose, so the document does not vary with how a server phrased it.
fn resolution_json(resolution: &Resolution) -> Value {
    let mut value = json!({ "refs": resolution.refs, "resolved": resolution.resolved });
    if let Some(reason) = resolution.reason
        && let Some(map) = value.as_object_mut()
    {
        map.insert("reason".to_owned(), json!(reason));
    }
    value
}

/// The working tree has no ref name, so it is `null` on the head side.
fn range_json(range: &RefRange) -> Value {
    let head = match &range.head {
        Rev::Ref(name) => Some(name.as_str()),
        Rev::WorkingTree => None,
    };
    let mode = match range.mode {
        DiffMode::MergeBase => "...",
        DiffMode::Direct => "..",
    };
    json!({ "base": range.base, "head": head, "mode": mode })
}

/// An unparseable file has no `ChangeSet` to serialize, so it is named in
/// the document's `unparseable` list instead of `files`.
fn file_json(file: &FileChange) -> Option<Value> {
    let (status, changeset) = match &file.kind {
        FileChangeKind::Deleted(changeset) => ("deleted", changeset),
        FileChangeKind::Changed(changeset) => ("changed", changeset),
        FileChangeKind::Unparseable => return None,
    };
    let items: Vec<Value> = changeset.blocks.iter().map(view_json).collect();
    Some(json!({
        "path": file.path.display().to_string(),
        "status": status,
        "items": items,
    }))
}

/// The item's path is omitted: it always equals the enclosing file
/// entry's. A modified item carries its base-side signature and line
/// under `before`.
fn view_json(view: &ItemView) -> Value {
    let item = &view.item;
    let refs: Vec<&str> = item.refs.iter().map(|r| r.name.as_str()).collect();
    let members: Vec<Value> = view.members.iter().map(view_json).collect();
    let resolved: Vec<Value> = item
        .refs
        .iter()
        .filter_map(|reference| {
            reference.definition.as_ref().map(|definition| {
                json!({
                    "name": reference.name,
                    "path": definition.path.display().to_string(),
                    "line": definition.line.0,
                })
            })
        })
        .collect();
    let mut value = json!({
        "status": view.status.as_str(),
        "kind": item.id.kind.as_str(),
        "name": item.id.name,
        "signature": item.signature,
        "line": item.line.0,
        "refs": refs,
        "members": members,
    });
    if !resolved.is_empty()
        && let Some(map) = value.as_object_mut()
    {
        map.insert("resolved".to_owned(), Value::Array(resolved));
    }
    if let ItemStatus::Modified { before } = &view.status
        && let Some(map) = value.as_object_mut()
    {
        map.insert(
            "before".to_owned(),
            json!({ "signature": before.signature, "line": before.line.0 }),
        );
    }
    value
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::core::{ChangeSet, Coverage, Tier};
    use crate::item::{Item, ItemId, Kind, Line, Placement, Position, TypeRef};

    fn item(name: &str, kind: Kind, sig: &str, line: u32) -> Item {
        Item {
            id: ItemId {
                path: PathBuf::from("f.go"),
                kind,
                name: name.into(),
            },
            signature: sig.into(),
            shape: sig.into(),
            line: Line(line),
            parent: None,
            refs: Vec::new(),
            placement: Placement::TopLevel,
            footer: None,
        }
    }

    fn range(head: Rev, mode: DiffMode) -> RefRange {
        RefRange {
            base: "origin/main".into(),
            head,
            mode,
        }
    }

    fn render_with(review: &[FileChange], range: &RefRange, coverage: Coverage) -> Value {
        let meta = ReviewMeta {
            absolem: "9.9.9",
            range,
            tier: Tier::Syntactic,
            resolution: None,
            coverage,
        };
        let mut buf = Vec::new();
        render_json(&mut buf, review, &meta).unwrap();
        serde_json::from_slice(&buf).unwrap()
    }

    fn render(review: &[FileChange]) -> Value {
        let head = range(Rev::Ref("HEAD".into()), DiffMode::MergeBase);
        let coverage = Coverage {
            analyzed: review.len(),
            skipped: 0,
            unparseable: 0,
            tests: 0,
        };
        render_with(review, &head, coverage)
    }

    /// The v3 envelope every document shares, around `files`.
    fn document(analyzed: usize, files: &Value) -> Value {
        json!({
            "version": 3,
            "absolem": "9.9.9",
            "tier": "syntactic",
            "range": { "base": "origin/main", "head": "HEAD", "mode": "..." },
            "analyzed": analyzed,
            "skipped": 0,
            "unparseable": [],
            "files": files,
        })
    }

    #[test]
    fn empty_review_carries_the_v3_envelope() {
        assert_eq!(render(&[]), document(0, &json!([])));
    }

    #[test]
    fn test_only_files_are_counted_only_when_the_flag_was_on() {
        let head = range(Rev::Ref("HEAD".into()), DiffMode::MergeBase);
        let coverage = Coverage {
            analyzed: 2,
            skipped: 0,
            unparseable: 0,
            tests: 2,
        };
        let mut expected = document(2, &json!([]));
        expected
            .as_object_mut()
            .unwrap()
            .insert("tests_excluded".to_owned(), json!(2));
        assert_eq!(render_with(&[], &head, coverage), expected);
        // A run without the flag writes no such key at all.
        assert_eq!(render(&[]), document(0, &json!([])));
    }

    #[test]
    fn coverage_tells_nothing_analyzed_from_untouched() {
        let head = range(Rev::Ref("HEAD".into()), DiffMode::MergeBase);
        let nothing_analyzed = Coverage {
            analyzed: 0,
            skipped: 4,
            unparseable: 0,
            tests: 0,
        };
        let untouched = Coverage {
            analyzed: 2,
            skipped: 4,
            unparseable: 0,
            tests: 0,
        };
        let doc = render_with(&[], &head, nothing_analyzed);
        assert_eq!((&doc["analyzed"], &doc["skipped"]), (&json!(0), &json!(4)));
        let doc = render_with(&[], &head, untouched);
        assert_eq!((&doc["analyzed"], &doc["skipped"]), (&json!(2), &json!(4)));
    }

    #[test]
    fn range_names_both_sides_and_the_mode() {
        let direct = range(Rev::Ref("feature".into()), DiffMode::Direct);
        assert_eq!(
            render_with(&[], &direct, Coverage::default())["range"],
            json!({ "base": "origin/main", "head": "feature", "mode": ".." })
        );
    }

    #[test]
    fn working_tree_head_is_null() {
        let worktree = range(Rev::WorkingTree, DiffMode::MergeBase);
        assert_eq!(
            render_with(&[], &worktree, Coverage::default())["range"],
            json!({ "base": "origin/main", "head": null, "mode": "..." })
        );
    }

    #[test]
    fn output_ends_with_a_newline() {
        let head = range(Rev::WorkingTree, DiffMode::MergeBase);
        let meta = ReviewMeta {
            absolem: "9.9.9",
            range: &head,
            tier: Tier::Syntactic,
            resolution: None,
            coverage: Coverage::default(),
        };
        let mut buf = Vec::new();
        render_json(&mut buf, &[], &meta).unwrap();
        assert_eq!(buf.last(), Some(&b'\n'));
    }

    #[test]
    fn blocks_nest_members_with_statuses_and_refs() {
        let mut func = item("F", Kind::Function, "func F() *Client", 3);
        func.refs = vec![TypeRef::displayed(
            "Client",
            Position {
                line: 3,
                column: 20,
            },
        )];
        let block = ItemView {
            status: ItemStatus::Unchanged,
            item: item("Kind", Kind::Enum, "pub enum Kind", 10),
            members: vec![ItemView {
                status: ItemStatus::Modified {
                    before: Box::new(item("Kind::A", Kind::Variant, "Kind::A", 11)),
                },
                item: item("Kind::A", Kind::Variant, "Kind::A(u8)", 12),
                members: Vec::new(),
            }],
        };
        let review = vec![FileChange {
            path: PathBuf::from("f.go"),
            kind: FileChangeKind::Changed(ChangeSet {
                blocks: vec![
                    ItemView {
                        status: ItemStatus::Added,
                        item: func,
                        members: Vec::new(),
                    },
                    block,
                ],
            }),
        }];
        assert_eq!(
            render(&review),
            document(
                1,
                &json!([{
                    "path": "f.go",
                    "status": "changed",
                    "items": [
                        {
                            "status": "added",
                            "kind": "function",
                            "name": "F",
                            "signature": "func F() *Client",
                            "line": 3,
                            "refs": ["Client"],
                            "members": [],
                        },
                        {
                            "status": "unchanged",
                            "kind": "enum",
                            "name": "Kind",
                            "signature": "pub enum Kind",
                            "line": 10,
                            "refs": [],
                            "members": [{
                                "status": "modified",
                                "kind": "variant",
                                "name": "Kind::A",
                                "signature": "Kind::A(u8)",
                                "line": 12,
                                "refs": [],
                                "members": [],
                                "before": { "signature": "Kind::A", "line": 11 },
                            }],
                        },
                    ],
                }]),
            )
        );
    }

    #[test]
    fn a_semantic_review_reports_the_tier_and_resolved_edges() {
        let mut func = item("F", Kind::Function, "func F() *Client", 3);
        func.refs = vec![
            TypeRef {
                name: "Client".into(),
                at: Position {
                    line: 3,
                    column: 20,
                },
                definition: Some(crate::item::Definition {
                    path: PathBuf::from("store/store.go"),
                    line: Line(3),
                }),
            },
            TypeRef::displayed(
                "Server",
                Position {
                    line: 3,
                    column: 30,
                },
            ),
        ];
        let review = vec![FileChange {
            path: PathBuf::from("f.go"),
            kind: FileChangeKind::Changed(ChangeSet {
                blocks: vec![ItemView {
                    status: ItemStatus::Added,
                    item: func,
                    members: Vec::new(),
                }],
            }),
        }];
        let head = range(Rev::Ref("HEAD".into()), DiffMode::MergeBase);
        let meta = ReviewMeta {
            absolem: "9.9.9",
            range: &head,
            tier: Tier::Semantic,
            resolution: Some(Resolution {
                refs: 2,
                resolved: 1,
                reason: None,
            }),
            coverage: Coverage {
                analyzed: 1,
                skipped: 0,
                unparseable: 0,
                tests: 0,
            },
        };
        let mut buf = Vec::new();
        render_json(&mut buf, &review, &meta).unwrap();
        let doc: Value = serde_json::from_slice(&buf).unwrap();
        assert_eq!(doc["tier"], "semantic");
        assert_eq!(doc["resolution"], json!({ "refs": 2, "resolved": 1 }));
        let item = &doc["files"][0]["items"][0];
        // `refs` stays the names as written; `resolved` says where they go.
        assert_eq!(item["refs"], json!(["Client", "Server"]));
        assert_eq!(
            item["resolved"],
            json!([{ "name": "Client", "path": "store/store.go", "line": 3 }])
        );
    }

    #[test]
    fn a_weaker_tier_names_why_and_omits_unresolved_edges() {
        let review = vec![FileChange {
            path: PathBuf::from("f.go"),
            kind: FileChangeKind::Changed(ChangeSet {
                blocks: vec![ItemView {
                    status: ItemStatus::Added,
                    item: item("F", Kind::Function, "func F() *Client", 3),
                    members: Vec::new(),
                }],
            }),
        }];
        let head = range(Rev::Ref("HEAD".into()), DiffMode::MergeBase);
        let meta = ReviewMeta {
            absolem: "9.9.9",
            range: &head,
            tier: Tier::Syntactic,
            resolution: Some(Resolution {
                refs: 4,
                resolved: 0,
                reason: Some("no-module"),
            }),
            coverage: Coverage::default(),
        };
        let mut buf = Vec::new();
        render_json(&mut buf, &review, &meta).unwrap();
        let doc: Value = serde_json::from_slice(&buf).unwrap();
        assert_eq!(doc["tier"], "syntactic");
        assert_eq!(
            doc["resolution"],
            json!({ "refs": 4, "resolved": 0, "reason": "no-module" })
        );
        assert!(doc["files"][0]["items"][0].get("resolved").is_none());
    }

    #[test]
    fn deleted_file_has_deleted_status_and_removed_items() {
        let review = vec![FileChange {
            path: PathBuf::from("gone.rs"),
            kind: FileChangeKind::Deleted(ChangeSet {
                blocks: vec![ItemView {
                    status: ItemStatus::Removed,
                    item: item("f", Kind::Function, "pub fn f()", 3),
                    members: Vec::new(),
                }],
            }),
        }];
        assert_eq!(
            render(&review),
            document(
                1,
                &json!([{
                    "path": "gone.rs",
                    "status": "deleted",
                    "items": [{
                        "status": "removed",
                        "kind": "function",
                        "name": "f",
                        "signature": "pub fn f()",
                        "line": 3,
                        "refs": [],
                        "members": [],
                    }],
                }]),
            )
        );
    }

    #[test]
    fn unparseable_files_are_named_and_kept_out_of_files() {
        let head = range(Rev::Ref("HEAD".into()), DiffMode::MergeBase);
        let coverage = Coverage {
            analyzed: 0,
            skipped: 0,
            unparseable: 1,
            tests: 0,
        };
        let review = vec![FileChange {
            path: PathBuf::from("broken.go"),
            kind: FileChangeKind::Unparseable,
        }];
        assert_eq!(
            render_with(&review, &head, coverage),
            json!({
                "version": 3,
                "absolem": "9.9.9",
                "tier": "syntactic",
                "range": { "base": "origin/main", "head": "HEAD", "mode": "..." },
                "analyzed": 0,
                "skipped": 0,
                "unparseable": ["broken.go"],
                "files": [],
            })
        );
    }
}
