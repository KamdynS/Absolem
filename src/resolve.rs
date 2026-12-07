//! The semantic tier's seam: a `Resolver` turns a type reference into the
//! definition it points to.
//!
//! Resolution is extraction-side. It happens against a fixed tree at one
//! ref, never against the user's working checkout, so the same two refs
//! produce the same review whether or not anyone is editing. The
//! capability is deliberately narrow — *where is the definition of the
//! name at this position* — because that is all a `TypeRef` needs and
//! all the fakes in tests have to answer.
//!
//! `Semantic` owns the accounting: which sides were opened, how many
//! edges the review carries, and how many of them resolved. A review
//! claims the semantic tier only when every edge it holds resolved;
//! anything less reports the syntactic tier plus the counts, so a
//! frontend never claims more than the run achieved.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::core::{FileChange, FileChangeKind, ItemStatus, ItemView, Resolution, Tier};
use crate::item::{Definition, Item, Position};

/// Grants semantic resolution over one tree at one ref: given a file and
/// a position in it, the definition the name there points to.
///
/// Implementations are bound to a single tree, because that is what a
/// language server answers against. A fake answers from memory, which is
/// what keeps every test here free of temp dirs and subprocesses.
pub(crate) trait Resolver {
    /// The definition of the reference at `at` in `file`, or `None` when
    /// the server has none — a name it cannot resolve is not an error.
    /// `file` is relative to the tree the resolver reads, and is where
    /// the content lives, which across a rename is not where the item is
    /// keyed.
    fn definition(&mut self, file: &Path, at: Position)
    -> Result<Option<Definition>, ResolveError>;
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ResolveError {
    #[error("the language server timed out")]
    TimedOut,
    #[error("{0}")]
    Failed(String),
}

impl From<ResolveError> for Shortfall {
    fn from(error: ResolveError) -> Self {
        match error {
            ResolveError::TimedOut => Self::TimedOut,
            ResolveError::Failed(detail) => Self::Failed(detail),
        }
    }
}

/// Why a review did not reach the semantic tier. `Failed`'s detail is for
/// a human reading stderr; the document reports only the stable word, so
/// output never varies with a server's prose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Shortfall {
    /// No language server on the PATH.
    ServerMissing,
    /// The tree holds no `go.mod`, so there is no module to resolve in.
    NoModule,
    /// The tree is larger than the resolver will check out.
    TooLarge,
    /// The server failed; the detail is for humans.
    Failed(String),
    /// The server did not answer in time.
    TimedOut,
}

impl Shortfall {
    /// The word the JSON document reports for this shortfall.
    pub(crate) const fn as_str(&self) -> &'static str {
        match self {
            Self::ServerMissing => "server-missing",
            Self::NoModule => "no-module",
            Self::TooLarge => "tree-too-large",
            Self::Failed(_) => "server-failed",
            Self::TimedOut => "timed-out",
        }
    }
}

/// Which side of the review an item belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Base,
    Head,
}

/// A review's resolution state: one resolver per side when they opened,
/// the reason when they did not, and the edge counts. `refs` and
/// `resolved` cover both sides — a review is only semantic when the
/// edges it does not display resolved too.
pub(crate) struct Semantic<R> {
    base: Option<R>,
    head: Option<R>,
    /// Whether a frontend asked for resolved edges at all. A review that
    /// never asked reports no resolution block, so its output is what it
    /// would have been without a semantic tier.
    attempted: bool,
    shortfall: Option<Shortfall>,
    refs: usize,
    resolved: usize,
}

impl<R> Semantic<R> {
    /// A review that does not attempt resolution: no frontend consumes
    /// resolved edges today except JSON, so the others ask for nothing
    /// and pay nothing.
    pub(crate) const fn unasked() -> Self {
        Self {
            base: None,
            head: None,
            attempted: false,
            shortfall: None,
            refs: 0,
            resolved: 0,
        }
    }

    /// A review that tried, with whatever opened. A side is `None` when
    /// the resolver could not be opened; `shortfall` says why.
    pub(crate) const fn attempted(
        base: Option<R>,
        head: Option<R>,
        shortfall: Option<Shortfall>,
    ) -> Self {
        Self {
            base,
            head,
            attempted: true,
            shortfall,
            refs: 0,
            resolved: 0,
        }
    }

    /// The tier this review actually achieved.
    pub(crate) const fn tier(&self) -> Tier {
        if self.shortfall.is_none() && self.refs > 0 && self.resolved == self.refs {
            Tier::Semantic
        } else {
            Tier::Syntactic
        }
    }

    /// What to report about resolution, or `None` when the review never
    /// asked — and when no server was there to ask, so a run without
    /// `gopls` writes exactly what it wrote before this existed.
    pub(crate) fn resolution(&self) -> Option<Resolution> {
        if !self.attempted || self.shortfall == Some(Shortfall::ServerMissing) {
            return None;
        }
        let reason = matches!(self.tier(), Tier::Syntactic).then(|| {
            self.shortfall
                .as_ref()
                .map_or("incomplete", Shortfall::as_str)
        });
        Some(Resolution {
            refs: self.refs,
            resolved: self.resolved,
            reason,
        })
    }
}

/// How many reference edges a review carries: every `TypeRef` on every
/// row it shows, base snapshots included.
pub(crate) fn edges(review: &[FileChange]) -> usize {
    fn view_edges(view: &ItemView) -> usize {
        let before = match &view.status {
            ItemStatus::Modified { before } => before.refs.len(),
            _ => 0,
        };
        before + view.item.refs.len() + view.members.iter().map(view_edges).sum::<usize>()
    }
    review
        .iter()
        .filter_map(|file| match &file.kind {
            FileChangeKind::Deleted(changeset) | FileChangeKind::Changed(changeset) => {
                Some(&changeset.blocks)
            }
            FileChangeKind::Unparseable => None,
        })
        .map(|blocks| blocks.iter().map(view_edges).sum::<usize>())
        .sum()
}

/// Whether the review shows any base-side edge — a removed row, or a
/// modified row's base snapshot. Only then is a resolver over the base
/// tree needed at all; a review of pure additions has nothing to ask it.
pub(crate) fn needs_base(review: &[FileChange]) -> bool {
    fn view_needs_base(view: &ItemView) -> bool {
        let own = match &view.status {
            ItemStatus::Removed => !view.item.refs.is_empty(),
            ItemStatus::Modified { before } => !before.refs.is_empty(),
            _ => false,
        };
        own || view.members.iter().any(view_needs_base)
    }
    review.iter().any(|file| match &file.kind {
        FileChangeKind::Deleted(changeset) | FileChangeKind::Changed(changeset) => {
            changeset.blocks.iter().any(view_needs_base)
        }
        FileChangeKind::Unparseable => false,
    })
}

impl<R: Resolver> Semantic<R> {
    /// Resolves every reference edge the review carries, then counts
    /// them — so the counts describe exactly what the document shows,
    /// and a review claims the semantic tier only when all of it
    /// resolved.
    ///
    /// `resolvable` names the languages the wired resolvers understand:
    /// an edge in another language stays displayed and counts against
    /// the tier, which keeps a mixed review from claiming semantic
    /// fidelity. `base_paths` maps an item keyed under its head path to
    /// where its base content lives, which across a rename is not the
    /// same file.
    pub(crate) fn resolve(
        &mut self,
        review: &mut [FileChange],
        base_paths: &HashMap<PathBuf, PathBuf>,
        resolvable: impl Fn(&Path) -> bool,
    ) {
        for file in review.iter_mut() {
            match &mut file.kind {
                FileChangeKind::Deleted(changeset) | FileChangeKind::Changed(changeset) => {
                    self.resolve_blocks(&mut changeset.blocks, base_paths, &resolvable);
                }
                FileChangeKind::Unparseable => {}
            }
        }
    }

    fn resolve_blocks(
        &mut self,
        blocks: &mut [ItemView],
        base_paths: &HashMap<PathBuf, PathBuf>,
        resolvable: &impl Fn(&Path) -> bool,
    ) {
        for block in blocks {
            // A removed row is the base side; everything else the review
            // shows comes from head. A modified row carries a base
            // snapshot, which is an edge of its own.
            let side = match block.status {
                ItemStatus::Removed => Side::Base,
                _ => Side::Head,
            };
            if let ItemStatus::Modified { before } = &mut block.status {
                self.resolve_item(before, Side::Base, base_paths, resolvable);
            }
            self.resolve_item(&mut block.item, side, base_paths, resolvable);
            self.resolve_blocks(&mut block.members, base_paths, resolvable);
        }
    }

    fn resolve_item(
        &mut self,
        item: &mut Item,
        side: Side,
        base_paths: &HashMap<PathBuf, PathBuf>,
        resolvable: &impl Fn(&Path) -> bool,
    ) {
        let carries = resolvable(&item.id.path);
        let file = match side {
            Side::Base => base_paths.get(&item.id.path).unwrap_or(&item.id.path),
            Side::Head => &item.id.path,
        };
        for reference in &mut item.refs {
            let asked = if carries && self.shortfall.is_none() {
                self.resolver(side)
                    .map(|resolver| resolver.definition(file, reference.at))
            } else {
                None
            };
            match asked {
                Some(Ok(definition)) => reference.definition = definition,
                Some(Err(error)) => self.shortfall = Some(error.into()),
                None => {}
            }
            self.refs += 1;
            self.resolved += usize::from(reference.definition.is_some());
        }
    }

    /// A one-line note for stderr: what resolution could not do, or how
    /// much of it was done. `None` when the tier already says it all.
    pub(crate) fn note(&self) -> Option<String> {
        if !self.attempted {
            return None;
        }
        match &self.shortfall {
            None if matches!(self.tier(), Tier::Semantic) => None,
            None => Some(format!(
                "{} of {} reference edges resolved; reporting the syntactic tier",
                self.resolved, self.refs
            )),
            Some(Shortfall::ServerMissing) => Some(
                "gopls is not on the PATH; type references stay displayed (syntactic tier)"
                    .to_owned(),
            ),
            Some(Shortfall::NoModule) => Some(
                "no go.mod in the tree; type references stay displayed (syntactic tier)".to_owned(),
            ),
            Some(Shortfall::TooLarge) => Some(
                "the tree is too large to check out; type references stay displayed \
                 (syntactic tier)"
                    .to_owned(),
            ),
            Some(Shortfall::Failed(detail)) => Some(format!(
                "gopls could not resolve this tree ({detail}); reporting the syntactic tier"
            )),
            Some(Shortfall::TimedOut) => {
                Some("gopls timed out; reporting the syntactic tier".to_owned())
            }
        }
    }

    const fn resolver(&mut self, side: Side) -> Option<&mut R> {
        match side {
            Side::Base => self.base.as_mut(),
            Side::Head => self.head.as_mut(),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;

    use super::*;
    use crate::core::ChangeSet;
    use crate::item::{ItemId, Kind, Line, Placement, TypeRef};

    /// Answers from a map; `fails` makes every call error instead.
    #[derive(Default)]
    struct FakeResolver {
        answers: HashMap<(PathBuf, Position), Option<Definition>>,
        fails: bool,
        asked: Vec<(PathBuf, Position)>,
    }

    impl FakeResolver {
        fn answering(answers: &[(&str, Position, Option<Definition>)]) -> Self {
            let answers = answers
                .iter()
                .map(|(file, at, def)| ((PathBuf::from(*file), *at), def.clone()))
                .collect();
            Self {
                answers,
                fails: false,
                asked: Vec::new(),
            }
        }
    }

    impl Resolver for FakeResolver {
        fn definition(
            &mut self,
            file: &Path,
            at: Position,
        ) -> Result<Option<Definition>, ResolveError> {
            if self.fails {
                return Err(ResolveError::Failed("server exploded".into()));
            }
            self.asked.push((file.to_path_buf(), at));
            Ok(self
                .answers
                .get(&(file.to_path_buf(), at))
                .cloned()
                .flatten())
        }
    }

    fn definition(path: &str, line: u32) -> Definition {
        Definition {
            path: PathBuf::from(path),
            line: Line(line),
        }
    }

    fn at(line: u32, column: u32) -> Position {
        Position { line, column }
    }

    fn item(path: &str, name: &str, refs: &[(&str, Position)]) -> Item {
        Item {
            id: ItemId {
                path: PathBuf::from(path),
                kind: Kind::Function,
                name: name.into(),
            },
            signature: format!("func {name}()"),
            shape: format!("func {name}()"),
            line: Line(1),
            parent: None,
            refs: refs
                .iter()
                .map(|(name, at)| TypeRef::displayed(*name, *at))
                .collect(),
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

    fn review(blocks: Vec<ItemView>) -> Vec<FileChange> {
        vec![FileChange {
            path: PathBuf::from("f.go"),
            kind: FileChangeKind::Changed(ChangeSet { blocks }),
        }]
    }

    fn go(_: &Path) -> bool {
        true
    }

    fn resolving(answers: &[(&str, Position, Option<Definition>)]) -> Semantic<FakeResolver> {
        Semantic::attempted(
            Some(FakeResolver::answering(answers)),
            Some(FakeResolver::answering(answers)),
            None,
        )
    }

    fn edge_counts(semantic: &Semantic<FakeResolver>) -> (usize, usize) {
        let resolution = semantic.resolution().unwrap();
        (resolution.refs, resolution.resolved)
    }

    #[test]
    fn resolves_every_edge_in_the_review_and_counts_them() {
        let mut semantic = resolving(&[
            ("f.go", at(3, 10), Some(definition("types.go", 5))),
            ("f.go", at(3, 24), Some(definition("types.go", 9))),
        ]);
        let mut review = review(vec![leaf(
            ItemStatus::Added,
            item("f.go", "F", &[("Client", at(3, 10)), ("Server", at(3, 24))]),
        )]);
        semantic.resolve(&mut review, &HashMap::new(), go);
        let refs = &review[0].kind;
        let FileChangeKind::Changed(changeset) = refs else {
            unreachable!()
        };
        let refs = &changeset.blocks[0].item.refs;
        assert_eq!(refs[0].definition, Some(definition("types.go", 5)));
        assert_eq!(refs[1].definition, Some(definition("types.go", 9)));
        assert_eq!(edge_counts(&semantic), (2, 2));
        assert_eq!(semantic.tier(), Tier::Semantic);
    }

    #[test]
    fn a_reference_the_server_does_not_know_stays_displayed() {
        let mut semantic = resolving(&[("f.go", at(3, 10), None)]);
        let mut review = review(vec![leaf(
            ItemStatus::Added,
            item("f.go", "F", &[("Missing", at(3, 10))]),
        )]);
        semantic.resolve(&mut review, &HashMap::new(), go);
        assert_eq!(edge_counts(&semantic), (1, 0));
        assert_eq!(semantic.tier(), Tier::Syntactic);
        assert_eq!(semantic.resolution().unwrap().reason, Some("incomplete"));
    }

    #[test]
    fn removed_rows_and_base_snapshots_ask_the_base_resolver() {
        let mut semantic = resolving(&[
            ("old.go", at(3, 4), Some(definition("types.go", 1))),
            ("old.go", at(6, 4), Some(definition("types.go", 2))),
        ]);
        let modified = ItemView {
            status: ItemStatus::Modified {
                before: Box::new(item("old.go", "F", &[("Client", at(6, 4))])),
            },
            item: item("old.go", "F", &[]),
            members: Vec::new(),
        };
        let removed = leaf(
            ItemStatus::Removed,
            item("old.go", "Gone", &[("Server", at(3, 4))]),
        );
        let mut review = review(vec![modified, removed]);
        // The review is keyed under `f.go`, the content lived at `old.go`.
        let base_paths = HashMap::from([(PathBuf::from("old.go"), PathBuf::from("old.go"))]);
        semantic.resolve(&mut review, &base_paths, go);
        assert_eq!(edge_counts(&semantic), (2, 2));
    }

    #[test]
    fn a_renamed_file_resolves_where_its_base_content_lives() {
        let mut semantic = resolving(&[("gone.go", at(3, 4), Some(definition("types.go", 1)))]);
        let renamed = item("new.go", "F", &[("Client", at(3, 4))]);
        let mut review = review(vec![leaf(ItemStatus::Removed, renamed)]);
        let base_paths = HashMap::from([(PathBuf::from("new.go"), PathBuf::from("gone.go"))]);
        semantic.resolve(&mut review, &base_paths, go);
        assert_eq!(edge_counts(&semantic), (1, 1));
    }

    #[test]
    fn a_server_error_stops_the_pass_and_reports_the_shortfall() {
        let mut semantic = Semantic::attempted(
            None,
            Some(FakeResolver {
                fails: true,
                ..FakeResolver::default()
            }),
            None,
        );
        let mut review = review(vec![leaf(
            ItemStatus::Added,
            item("f.go", "F", &[("A", at(1, 1)), ("B", at(1, 2))]),
        )]);
        semantic.resolve(&mut review, &HashMap::new(), go);
        assert_eq!(edge_counts(&semantic), (2, 0));
        assert_eq!(semantic.resolution().unwrap().reason, Some("server-failed"));
        assert_eq!(semantic.tier(), Tier::Syntactic);
    }

    #[test]
    fn an_edge_in_an_unsupported_language_counts_against_the_tier() {
        let mut semantic = resolving(&[]);
        let mut review = review(vec![leaf(
            ItemStatus::Added,
            item("lib.rs", "f", &[("Handle", at(2, 12))]),
        )]);
        semantic.resolve(&mut review, &HashMap::new(), |path| {
            path.extension().is_some_and(|extension| extension == "go")
        });
        assert_eq!(edge_counts(&semantic), (1, 0));
        assert_eq!(semantic.tier(), Tier::Syntactic);
    }

    #[test]
    fn members_are_resolved_too() {
        let mut semantic = resolving(&[("f.go", at(4, 8), Some(definition("types.go", 1)))]);
        let member = leaf(
            ItemStatus::Unchanged,
            item("f.go", "S.field", &[("Client", at(4, 8))]),
        );
        let block = ItemView {
            status: ItemStatus::Unchanged,
            item: item("f.go", "S", &[]),
            members: vec![member],
        };
        let mut review = review(vec![block]);
        semantic.resolve(&mut review, &HashMap::new(), go);
        assert_eq!(edge_counts(&semantic), (1, 1));
    }

    fn semantic(counts: (usize, usize), shortfall: Option<Shortfall>) -> Semantic<FakeResolver> {
        let mut semantic = Semantic::attempted(None, None, shortfall);
        semantic.refs = counts.0;
        semantic.resolved = counts.1;
        semantic
    }

    #[test]
    fn tier_is_semantic_only_when_every_edge_resolved() {
        assert_eq!(
            semantic((9, 9), None).tier(),
            Tier::Semantic,
            "every edge resolved"
        );
        assert_eq!(
            semantic((9, 7), None).tier(),
            Tier::Syntactic,
            "a partial pass is the weaker tier"
        );
        assert_eq!(
            semantic((9, 9), Some(Shortfall::TimedOut)).tier(),
            Tier::Syntactic,
            "a shortfall still counts"
        );
        assert_eq!(
            semantic((0, 0), None).tier(),
            Tier::Syntactic,
            "resolving nothing is not a semantic claim"
        );
    }

    #[test]
    fn a_partial_pass_reports_the_counts_and_a_reason() {
        let resolution = semantic((9, 7), None).resolution().unwrap();
        assert_eq!(resolution.refs, 9);
        assert_eq!(resolution.resolved, 7);
        assert_eq!(resolution.reason, Some("incomplete"));

        let resolution = semantic((9, 0), Some(Shortfall::Failed("x".into())))
            .resolution()
            .unwrap();
        assert_eq!(resolution.reason, Some("server-failed"));
    }

    #[test]
    fn a_semantic_review_reports_counts_without_a_reason() {
        let resolution = semantic((4, 4), None).resolution().unwrap();
        assert_eq!(resolution.reason, None);
    }

    #[test]
    fn an_unasked_review_reports_nothing() {
        let unasked: Semantic<FakeResolver> = Semantic::unasked();
        assert_eq!(unasked.tier(), Tier::Syntactic);
        assert!(unasked.resolution().is_none());
        assert!(unasked.note().is_none());
    }

    #[test]
    fn a_missing_server_reports_nothing_so_output_stays_as_it_was() {
        let missing = semantic((4, 0), Some(Shortfall::ServerMissing));
        assert_eq!(missing.tier(), Tier::Syntactic);
        assert!(missing.resolution().is_none());
        assert_eq!(
            missing.note().unwrap(),
            "gopls is not on the PATH; type references stay displayed (syntactic tier)"
        );
    }

    #[test]
    fn a_partial_run_says_how_much_resolved() {
        assert_eq!(
            semantic((9, 7), None).note().unwrap(),
            "7 of 9 reference edges resolved; reporting the syntactic tier"
        );
    }
}
