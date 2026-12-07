//! `absolem` entrypoint and composition root.

mod core;
mod git;
mod gopls;
mod item;
mod json;
mod layout;
mod lsp;
mod markdown;
mod producer;
mod render;
mod resolve;
mod surface;
mod tui;

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, anyhow};
use clap::Parser;

use crate::core::{Coverage, FileChange, FileChangeKind, TypeIndex, diff};
use crate::git::{ChangeStatus, ChangedFile, DiffMode, GitError, GitRepo, RealGit, RefRange, Rev};
use crate::item::Line;
use crate::producer::{ExtractOptions, Extraction, Producer, ProducerError, Registry};
use crate::resolve::Semantic;
use crate::surface::Surface;
use crate::tui::EditorLauncher;

/// The user's editor, invoked as `editor +LINE PATH` — the convention
/// the vi lineage (nvim included), nano, and emacs all accept. Strictly
/// `$VISUAL` / `$EDITOR`: absolem never guesses an editor the user
/// didn't choose. Constructed only here, at the composition root.
struct RealEditor {
    command: Option<String>,
    /// Review paths are repo-root-relative; they are joined here so the
    /// editor opens the right file however deep the invocation was.
    repo_root: PathBuf,
}

impl RealEditor {
    fn from_env(repo_root: PathBuf) -> Self {
        let command = choose_editor(std::env::var("VISUAL").ok(), std::env::var("EDITOR").ok());
        Self { command, repo_root }
    }
}

/// The first non-blank of `$VISUAL`, then `$EDITOR`.
fn choose_editor(visual: Option<String>, editor: Option<String>) -> Option<String> {
    [visual, editor]
        .into_iter()
        .flatten()
        .find(|c| !c.trim().is_empty())
}

/// The `sh` arguments that run `command` the way git runs an editor:
/// `sh -c '<command> "$@"'`, so a command with arguments (`code -w`) or
/// quoting works. The line and path stay positional — never spliced into
/// the shell string.
fn editor_sh_args(command: &str, path: &Path, line: Line) -> Vec<OsString> {
    vec![
        "-c".into(),
        format!("{command} \"$@\"").into(),
        command.into(),
        format!("+{line}").into(),
        path.into(),
    ]
}

impl EditorLauncher for RealEditor {
    // The editor edge: the composition root spawns the user's editor here, the
    // way `RealGit` owns the git subprocess (docs/STYLE.md §3).
    #[allow(
        clippy::disallowed_types,
        reason = "this impl is the editor capability's real implementation"
    )]
    fn open(&self, path: &Path, line: Line) -> std::io::Result<()> {
        let Some(command) = &self.command else {
            return Err(std::io::Error::other(
                "$VISUAL / $EDITOR is not set — set one to jump into your editor",
            ));
        };
        let status = std::process::Command::new("sh")
            .args(editor_sh_args(command, &self.repo_root.join(path), line))
            .status()
            .map_err(|e| std::io::Error::other(format!("could not run `{command}`: {e}")))?;
        if status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other(format!(
                "`{command}` exited with {status}"
            )))
        }
    }
}

#[derive(Parser, Debug)]
#[command(
    version,
    about = "Surface the structural shape of a change before review."
)]
struct Cli {
    /// What to review: `base..head`, `base...head`, or a bare `base`
    /// (head defaults to HEAD). A bare base and `...` diff against the
    /// merge base, matching what forges show on a PR; `..` diffs the two
    /// trees directly. The default base is the branch origin/HEAD points
    /// at, else the first of origin/main, origin/master, main, master
    /// that exists. With --pr, a bare base to review the PR against.
    range: Option<String>,

    /// Review the working tree — uncommitted changes and untracked
    /// files included — instead of HEAD. Combines with a base
    /// (`absolem main --worktree`) but not with an explicit head.
    #[arg(long, short = 'w')]
    worktree: bool,

    /// Fetch and review a pull/merge request from origin by number,
    /// against the default base or a bare base given after it
    /// (`absolem --pr 42 release/x`).
    #[arg(long, conflicts_with = "worktree")]
    pr: Option<u32>,

    /// Leave test code out of the review: Go `_test.go` files and test
    /// functions, Rust `tests/` directories and `#[cfg(test)]` items.
    #[arg(long)]
    no_tests: bool,

    #[command(flatten)]
    output: OutputFlags,
}

/// The mutually exclusive output selectors, grouped: they are one
/// choice, resolved to an `OutputMode` once at startup.
#[derive(clap::Args, Debug)]
struct OutputFlags {
    /// Print plain text instead of opening the interactive view. The
    /// default already falls back to plain text when stdout is not a
    /// terminal, so this is for forcing it (e.g. piping into a pager).
    #[arg(long, group = "output")]
    plain: bool,

    /// Emit the review as JSON (schema-versioned), for machine consumers
    /// like editor plugins.
    #[arg(long, group = "output")]
    json: bool,

    /// Emit the review as forge-flavored markdown, for a CI pipeline
    /// comment.
    #[arg(long, group = "output")]
    markdown: bool,
}

/// Which frontend gets the review. Decided once, at the edge, from the
/// flags and whether stdout is a terminal.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OutputMode {
    Interactive,
    Plain,
    Json,
    Markdown,
}

impl Cli {
    fn output_mode(&self) -> OutputMode {
        if self.output.json {
            OutputMode::Json
        } else if self.output.markdown {
            OutputMode::Markdown
        } else if self.output.plain || !std::io::stdout().is_terminal() {
            OutputMode::Plain
        } else {
            OutputMode::Interactive
        }
    }
}

fn main() -> ExitCode {
    match run(&Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "absolem: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: &Cli) -> Result<()> {
    // All paths in a review are repo-root-relative, so the process is
    // re-homed to the top level: running from a subdirectory then
    // behaves identically to running from the root.
    let cwd = std::env::current_dir().context("failed to read current working directory")?;
    let repo_root = RealGit::new(cwd)
        .toplevel()
        .map_err(|_| anyhow!("not inside a git repository"))?;
    let git = RealGit::new(repo_root.clone());

    let range = match cli.pr {
        Some(number) => {
            let base = pr_base(&git, cli.range.as_deref())?;
            let head = git
                .fetch_pr_head(number)
                .with_context(|| format!("failed to fetch PR/MR {number} from origin"))?;
            RefRange {
                base,
                head: Rev::Ref(head),
                mode: DiffMode::MergeBase,
            }
        }
        None => resolve_range(&git, cli.range.as_deref(), cli.worktree)?,
    };
    verify_range(&git, &range)?;
    // Before the diff: a three-dot diff with no merge base fails inside
    // git, where the shallow-clone hint cannot be attached.
    let base_rev = base_rev(&git, &range)?;
    let changed = git
        .changed_files(&range)
        .with_context(|| format!("git diff {range} failed"))?;

    let mut registry = Registry::with_defaults().context("failed to initialize parsers")?;
    let (source_files, skipped) = split_supported(&registry, changed);

    // The path base content lives at, for the rows resolution has to
    // ask about on the base side: across a rename that is the old path.
    let base_paths: HashMap<PathBuf, PathBuf> = source_files
        .iter()
        .filter_map(|file| match &file.status {
            ChangeStatus::Renamed { from } => Some((file.path.clone(), from.clone())),
            _ => None,
        })
        .collect();
    let options = ExtractOptions {
        include_tests: !cli.no_tests,
    };
    let built = build_review(
        &git,
        &mut registry,
        &base_rev,
        &range.head,
        &source_files,
        options,
    )?;
    let mut review = built.changes;

    // Only the JSON frontend reports resolution against the review, so
    // only it asks here — against the review it will print, not the whole
    // tree. The TUI resolves the head-wide index in the background instead
    // (below), so its first frame still shells out to nothing.
    let semantic = if cli.output_mode() == OutputMode::Json {
        let mut semantic = open_semantic(&git, &base_rev, &range.head, &source_files, &review);
        semantic.resolve(&mut review, &base_paths, resolvable);
        semantic
    } else {
        Semantic::unasked()
    };
    let coverage = Coverage {
        analyzed: source_files.len() - built.unparseable,
        skipped,
        unparseable: built.unparseable,
        tests: built.tests,
    };
    if let Some(note) = semantic.note() {
        let _ = writeln!(std::io::stderr(), "absolem: {note}");
    }

    let meta = render::ReviewMeta {
        absolem: env!("CARGO_PKG_VERSION"),
        range: &range,
        tier: semantic.tier(),
        resolution: semantic.resolution(),
        coverage,
    };
    match cli.output_mode() {
        OutputMode::Plain => {
            let stdout = std::io::stdout();
            let mut out = stdout.lock();
            render::render_review(&mut out, &review, coverage)?;
        }
        OutputMode::Json => {
            let stdout = std::io::stdout();
            let mut out = stdout.lock();
            json::render_json(&mut out, &review, &meta)?;
        }
        OutputMode::Markdown => {
            let stdout = std::io::stdout();
            let mut out = stdout.lock();
            markdown::render_markdown(&mut out, &review, &meta)?;
        }
        OutputMode::Interactive => {
            // The review paints first; the index lands while it is open.
            // The index pass is the only thing on this path that shells
            // out, and it runs here, off the frame.
            let (nav_tx, nav_rx) = std::sync::mpsc::channel();
            let nav_git = RealGit::new(repo_root.clone());
            let head = range.head.clone();
            let reviewed = review.clone();
            std::thread::spawn(move || {
                let _ = nav_tx.send(build_navigation(&nav_git, &head, &reviewed, options));
            });
            tui::run(&review, &meta, nav_rx, &RealEditor::from_env(repo_root))
                .context("interactive view failed")?;
        }
    }

    Ok(())
}

/// Keeps the changed files a producer supports, counting the rest so
/// coverage can say how much of the change no producer looked at.
fn split_supported(registry: &Registry, changed: Vec<ChangedFile>) -> (Vec<ChangedFile>, usize) {
    let (supported, skipped): (Vec<_>, Vec<_>) = changed
        .into_iter()
        .partition(|f| registry.supports(&f.path));
    (supported, skipped.len())
}

/// Three-dot reviews compare against the merge base, so base content
/// must be read there — not at the base tip, which may have moved on.
/// The working tree's merge base is HEAD's.
fn base_rev(git: &impl GitRepo, range: &RefRange) -> Result<Rev> {
    let head_commit = match (&range.head, range.mode) {
        (_, DiffMode::Direct) => return Ok(Rev::Ref(range.base.clone())),
        (Rev::Ref(name), DiffMode::MergeBase) => name.as_str(),
        (Rev::WorkingTree, DiffMode::MergeBase) => "HEAD",
    };
    match git.merge_base(&range.base, head_commit) {
        Ok(sha) => Ok(Rev::Ref(sha)),
        Err(GitError::NoMergeBase) => Err(anyhow!(
            "`{}` and `{head_commit}` share no merge base. In a shallow clone, fetch full \
             history (`git fetch --unshallow`, or `fetch-depth: 0` with actions/checkout); \
             to compare the tips directly, use `{}..{head_commit}`",
            range.base,
            range.base,
        )),
        Err(e) => Err(anyhow!(e).context(format!(
            "git merge-base {} {head_commit} failed",
            range.base
        ))),
    }
}

/// An unborn HEAD — an empty repository, or an orphan branch — has
/// nothing to review against; saying so beats the "no default base" or
/// "unknown ref" errors it would otherwise hit. Only reviews that need
/// HEAD check it: two explicit refs compare fine without one.
fn ensure_has_commits(git: &impl GitRepo) -> Result<()> {
    if git
        .ref_exists("HEAD")
        .context("git rev-parse HEAD failed")?
    {
        Ok(())
    } else {
        Err(anyhow!(
            "HEAD has no commits yet (an empty repository or an unborn branch); there is \
             nothing to review against it, so commit first or pass two refs to compare"
        ))
    }
}

/// Every side of the range must name a commit before git sees it in any
/// other position, so a typo — or a `-`-prefixed string that git would
/// read as an option — stops here with a clear message.
fn verify_range(git: &impl GitRepo, range: &RefRange) -> Result<()> {
    // A working-tree review needs HEAD only to find its merge base.
    let head = match (&range.head, range.mode) {
        (Rev::Ref(name), _) => Some(name.as_str()),
        (Rev::WorkingTree, DiffMode::MergeBase) => Some("HEAD"),
        (Rev::WorkingTree, DiffMode::Direct) => None,
    };
    for rev in std::iter::once(range.base.as_str()).chain(head) {
        if !git
            .ref_exists(rev)
            .with_context(|| format!("git rev-parse {rev} failed"))?
        {
            if rev == "HEAD" {
                ensure_has_commits(git)?;
            }
            return Err(anyhow!(
                "`{rev}` is not a commit in this repository; check the branch, tag or SHA, \
                 and `git fetch` it if it only exists on a remote"
            ));
        }
    }
    Ok(())
}

/// Opens a resolver over each side of the review, when the change
/// touches Go at all — the one language the semantic tier covers today.
/// A side that cannot open is not fatal: the review falls back to the
/// displayed tier and reports why.
fn open_semantic(
    git: &impl GitRepo,
    base: &Rev,
    head: &Rev,
    files: &[ChangedFile],
    review: &[FileChange],
) -> Semantic<gopls::Gopls> {
    if !files.iter().any(|file| resolvable(&file.path)) || resolve::edges(review) == 0 {
        return Semantic::unasked();
    }
    let head_resolver = gopls::Gopls::open(git, head);
    // A review of pure additions has no base-side edge to ask about, so
    // it does not pay for a second checkout and server.
    let base_resolver = resolve::needs_base(review).then(|| gopls::Gopls::open(git, base));
    let shortfall = match (&base_resolver, &head_resolver) {
        (Some(Err(shortfall)), _) | (_, Err(shortfall)) => Some(shortfall.clone()),
        _ => None,
    };
    Semantic::attempted(
        base_resolver.and_then(Result::ok),
        head_resolver.ok(),
        shortfall,
    )
}

/// Whether a resolver understands this path's language. Go is the only
/// one so far; a Rust edge stays displayed and counts against the tier.
fn resolvable(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "go")
}

/// Diffs each changed file into the review the frontends consume. Files
/// whose API shape did not move are dropped here, so every `FileChange`
/// that survives is worth rendering. Returns the review and how many
/// files a producer could not parse.
/// What one review pass found: the changed files whose surface moved,
/// and the changed files it could not account for — the ones a producer
/// could not parse, and the test-only ones `--no-tests` left out.
struct BuiltReview {
    changes: Vec<FileChange>,
    unparseable: usize,
    tests: usize,
}

fn build_review(
    git: &impl GitRepo,
    registry: &mut Registry,
    base_rev: &Rev,
    head_rev: &Rev,
    files: &[ChangedFile],
    options: ExtractOptions,
) -> Result<BuiltReview> {
    let mut changes = Vec::new();
    let mut unparseable = 0;
    let mut tests = 0;
    for file in files {
        let Some(producer) = registry.for_path(&file.path) else {
            continue;
        };
        let base = match &file.status {
            ChangeStatus::Added => Extracted::Parsed(Extraction::missing()),
            // A renamed file's base content lives at its old path, but
            // is extracted under the new one so item identities line up
            // and a rename-plus-tweak diffs as the tweak.
            ChangeStatus::Renamed { from } => {
                surface_at(git, producer, base_rev, from, &file.path, options)?
            }
            ChangeStatus::Modified | ChangeStatus::Deleted => {
                surface_at(git, producer, base_rev, &file.path, &file.path, options)?
            }
        };
        // A deleted file diffs against nothing, so every item it held
        // shows as removed — the mirror of an added file.
        let deleted = file.status == ChangeStatus::Deleted;
        let head = if deleted {
            Extracted::Parsed(Extraction::missing())
        } else {
            surface_at(git, producer, head_rev, &file.path, &file.path, options)?
        };
        let (Extracted::Parsed(base), Extracted::Parsed(head)) = (base, head) else {
            unparseable += 1;
            changes.push(FileChange {
                path: file.path.clone(),
                kind: FileChangeKind::Unparseable,
            });
            continue;
        };
        let changeset = diff(&base.surface, &head.surface);
        // A file whose whole change was test code leaves the review
        // rather than appearing as an empty block.
        if changeset.is_empty() && (base.tests_excluded || head.tests_excluded) {
            tests += 1;
            continue;
        }
        let kind = if deleted {
            FileChangeKind::Deleted(changeset)
        } else if changeset.is_empty() {
            continue;
        } else {
            FileChangeKind::Changed(changeset)
        };
        changes.push(FileChange {
            path: file.path.clone(),
            kind,
        });
    }
    Ok(BuiltReview {
        changes,
        unparseable,
        tests,
    })
}

/// Extracts every supported file at `head` into the surfaces the TUI's
/// index is built from. Best-effort by design: a tree that cannot be
/// listed or read indexes nothing, and one unparseable file is skipped
/// rather than failing the index — it only powers an optional
/// affordance, not the review itself.
fn head_surfaces(git: &impl GitRepo, head: &Rev, options: ExtractOptions) -> Vec<Surface> {
    let Ok(mut registry) = Registry::with_defaults() else {
        return Vec::new();
    };
    let Ok(files) = git.ls_files(head) else {
        return Vec::new();
    };
    let supported: Vec<_> = files.into_iter().filter(|p| registry.supports(p)).collect();
    let Ok(sources) = git.read_many(head, &supported) else {
        return Vec::new();
    };
    let mut surfaces = Vec::new();
    for (path, source) in supported.iter().zip(sources) {
        if let Some(source) = source
            && let Some(producer) = registry.for_path(path)
            && let Ok(extraction) = producer.extract(path, &source, options)
        {
            surfaces.push(extraction.surface);
        }
    }
    surfaces
}

/// The head-wide index the TUI navigates: the tree at head parsed, then
/// its edges resolved through the user's `gopls` — in this background
/// thread, never on the first frame. The review's head rows take the same
/// definitions, so a row's `Tab` and the index's inverse agree on where an
/// edge points. A server that cannot open leaves both the name tier the
/// TUI had before and every row marked as a guess.
fn build_navigation(
    git: &impl GitRepo,
    head: &Rev,
    review: &[FileChange],
    options: ExtractOptions,
) -> tui::Navigation {
    let mut surfaces = head_surfaces(git, head, options);
    let edges = gopls::Gopls::open(git, head).map_or_else(
        |_| resolve::Edges::new(),
        |mut resolver| resolve::resolve_edges(&mut resolver, &mut surfaces, resolvable),
    );
    tui::Navigation {
        review: resolve::apply_edges(review, &edges),
        index: TypeIndex::build(&surfaces),
    }
}

/// What one side of a changed file yielded: a parsed `Surface`, or a
/// producer that could not parse it. A parse failure is a finding for the
/// review, not a reason to abort the run.
enum Extracted {
    Parsed(Extraction),
    Unparseable,
}

/// Extracts a Surface for the file at `read_path`@`rev`, keying its
/// items under `identity_path`. The two differ only across a rename,
/// where content is read from where it lived but identity follows the
/// head-side path.
fn surface_at(
    git: &impl GitRepo,
    producer: &mut dyn Producer,
    rev: &Rev,
    read_path: &Path,
    identity_path: &Path,
    options: ExtractOptions,
) -> Result<Extracted> {
    let source = git
        .read_at(rev, read_path)
        .with_context(|| format!("failed to read {}@{rev}", read_path.display()))?;
    match producer.extract(identity_path, &source, options) {
        Ok(extraction) => Ok(Extracted::Parsed(extraction)),
        Err(ProducerError::Parse) => Ok(Extracted::Unparseable),
        Err(e) => Err(anyhow!(e))
            .with_context(|| format!("failed to parse {}@{rev}", read_path.display())),
    }
}

/// Turns the optional CLI argument into a concrete `RefRange`. A missing
/// or empty side falls back to the default: origin/main (or a fallback
/// base) for the base; HEAD — or the working tree under `--worktree` —
/// for the head.
fn resolve_range(git: &impl GitRepo, raw: Option<&str>, worktree: bool) -> Result<RefRange> {
    let (base, head, mode) = raw.map_or((None, None, DiffMode::MergeBase), parse_range);
    let base = match base {
        Some(b) => b.to_owned(),
        None => resolve_base(git)?,
    };
    let head = match (worktree, head) {
        (true, Some(head)) => {
            return Err(anyhow!(
                "--worktree replaces the head side; `{head}` cannot also be given"
            ));
        }
        (true, None) => Rev::WorkingTree,
        (false, head) => Rev::Ref(head.unwrap_or("HEAD").to_owned()),
    };
    Ok(RefRange { base, head, mode })
}

/// The base a PR is reviewed against: a bare base when one is given —
/// the head is the PR's, so a range has no place here — else the
/// default base.
fn pr_base(git: &impl GitRepo, raw: Option<&str>) -> Result<String> {
    match raw.map(parse_range) {
        Some((_, Some(_), _) | (_, None, DiffMode::Direct)) => Err(anyhow!(
            "--pr takes a bare base, not a range; the head is the PR's"
        )),
        Some((Some(base), None, DiffMode::MergeBase)) => Ok(base.to_owned()),
        Some((None, None, DiffMode::MergeBase)) | None => resolve_base(git),
    }
}

/// A range side that was present and non-empty.
fn side(s: &str) -> Option<&str> {
    (!s.is_empty()).then_some(s)
}

/// Splits `base...head`, `base..head`, or a bare `base` into its sides
/// and the diff semantics. Empty sides come back as `None`.
fn parse_range(raw: &str) -> (Option<&str>, Option<&str>, DiffMode) {
    let (base, head, mode) = if let Some((base, head)) = raw.split_once("...") {
        (base, head, DiffMode::MergeBase)
    } else if let Some((base, head)) = raw.split_once("..") {
        (base, head, DiffMode::Direct)
    } else {
        (raw, "", DiffMode::MergeBase)
    };
    (side(base), side(head), mode)
}

/// Fallbacks when origin/HEAD is unset or dangling: the remote default
/// branch when one exists, the local one otherwise — a repo with no
/// remote is still reviewable.
const DEFAULT_BASES: &[&str] = &["origin/main", "origin/master", "main", "master"];

/// origin/HEAD names the remote's real default branch (`develop`,
/// `trunk`, …), so it wins over guessing by name.
fn resolve_base(git: &impl GitRepo) -> Result<String> {
    let origin_head = git
        .origin_head()
        .context("git symbolic-ref origin/HEAD failed")?;
    if let Some(branch) = origin_head
        && git
            .ref_exists(&branch)
            .with_context(|| format!("git rev-parse {branch} failed"))?
    {
        return Ok(branch);
    }
    for candidate in DEFAULT_BASES {
        if git
            .ref_exists(candidate)
            .with_context(|| format!("git rev-parse {candidate} failed"))?
        {
            return Ok((*candidate).to_owned());
        }
    }
    ensure_has_commits(git)?;
    Err(anyhow!(
        "no default base found (tried origin/HEAD, {}); pass one explicitly, e.g. `absolem <base>`",
        DEFAULT_BASES.join(", ")
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::git::{ChangedFile, GitError};

    #[derive(Default)]
    #[allow(clippy::struct_excessive_bools)]
    struct FakeGit {
        main_exists: bool,
        master_exists: bool,
        local_main_exists: bool,
        /// Where origin/HEAD points; the target resolves only if listed
        /// in `refs`.
        origin_head: Option<&'static str>,
        /// Refs that resolve besides the default-base candidates.
        refs: &'static [&'static str],
        no_commits: bool,
        no_merge_base: bool,
        files: Vec<ChangedFile>,
        contents: HashMap<String, String>,
    }

    impl GitRepo for FakeGit {
        fn ref_exists(&self, ref_name: &str) -> Result<bool, GitError> {
            Ok(match ref_name {
                "origin/main" => self.main_exists,
                "origin/master" => self.master_exists,
                "main" => self.local_main_exists,
                "HEAD" => !self.no_commits,
                other => self.refs.contains(&other),
            })
        }

        fn origin_head(&self) -> Result<Option<String>, GitError> {
            Ok(self.origin_head.map(str::to_owned))
        }

        fn changed_files(&self, _range: &RefRange) -> Result<Vec<ChangedFile>, GitError> {
            Ok(self.files.clone())
        }

        /// Identity: the fake treats every base ref as its own merge base.
        fn merge_base(&self, a: &str, _b: &str) -> Result<String, GitError> {
            if self.no_merge_base {
                return Err(GitError::NoMergeBase);
            }
            Ok(a.to_owned())
        }

        fn read_at(&self, rev: &Rev, path: &Path) -> Result<String, GitError> {
            let key = format!("{}:{}", rev, path.display());
            self.contents
                .get(&key)
                .cloned()
                .ok_or_else(|| GitError::UnexpectedOutput(format!("no content for {key}")))
        }

        fn read_many(&self, rev: &Rev, paths: &[PathBuf]) -> Result<Vec<Option<String>>, GitError> {
            Ok(paths.iter().map(|p| self.read_at(rev, p).ok()).collect())
        }

        fn ls_files(&self, _rev: &Rev) -> Result<Vec<PathBuf>, GitError> {
            Ok(self.files.iter().map(|f| f.path.clone()).collect())
        }

        fn fetch_pr_head(&self, _number: u32) -> Result<String, GitError> {
            Ok("FETCH_HEAD".to_owned())
        }
    }

    fn no_tests() -> ExtractOptions {
        ExtractOptions {
            include_tests: false,
        }
    }

    fn render_all(git: &FakeGit) -> String {
        render_all_with(git, ExtractOptions::all())
    }

    fn render_all_with(git: &FakeGit, options: ExtractOptions) -> String {
        let mut registry = Registry::with_defaults().unwrap();
        let (files, skipped) = split_supported(&registry, git.files.clone());
        let built = build_review(
            git,
            &mut registry,
            &Rev::Ref("origin/main".into()),
            &Rev::Ref("HEAD".into()),
            &files,
            options,
        )
        .unwrap();
        let coverage = Coverage {
            analyzed: files.len() - built.unparseable,
            skipped,
            unparseable: built.unparseable,
            tests: built.tests,
        };
        let mut buf: Vec<u8> = Vec::new();
        render::render_review(&mut buf, &built.changes, coverage).unwrap();
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn resolves_origin_main_when_present() {
        let git = FakeGit {
            main_exists: true,
            ..Default::default()
        };
        assert_eq!(resolve_base(&git).unwrap(), "origin/main");
    }

    #[test]
    fn falls_back_to_origin_master() {
        let git = FakeGit {
            master_exists: true,
            ..Default::default()
        };
        assert_eq!(resolve_base(&git).unwrap(), "origin/master");
    }

    #[test]
    fn errors_when_no_base_candidate_exists() {
        let git = FakeGit::default();
        let err = resolve_base(&git).unwrap_err().to_string();
        assert!(err.contains("origin/main"), "error names candidates: {err}");
    }

    #[test]
    fn falls_back_to_local_main_when_origin_is_absent() {
        let git = FakeGit {
            local_main_exists: true,
            ..Default::default()
        };
        assert_eq!(resolve_base(&git).unwrap(), "main");
    }

    #[test]
    fn prefers_origin_over_local() {
        let git = FakeGit {
            master_exists: true,
            local_main_exists: true,
            ..Default::default()
        };
        assert_eq!(resolve_base(&git).unwrap(), "origin/master");
    }

    fn range(base: &str, head: Rev, mode: DiffMode) -> RefRange {
        RefRange {
            base: base.into(),
            head,
            mode,
        }
    }

    #[test]
    fn verify_range_rejects_an_unknown_side() {
        let git = FakeGit {
            refs: &["feature"],
            ..Default::default()
        };
        let head = Rev::Ref("feature".into());
        let err = verify_range(&git, &range("nosuchref", head, DiffMode::MergeBase))
            .unwrap_err()
            .to_string();
        assert!(err.contains("`nosuchref` is not a commit"), "{err}");
        let err = verify_range(
            &git,
            &range("feature", Rev::Ref("--output=x".into()), DiffMode::Direct),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("`--output=x` is not a commit"), "{err}");
    }

    #[test]
    fn verify_range_accepts_known_sides_and_the_worktree() {
        let git = FakeGit {
            refs: &["feature"],
            ..Default::default()
        };
        verify_range(
            &git,
            &range("feature", Rev::Ref("HEAD".into()), DiffMode::MergeBase),
        )
        .unwrap();
        verify_range(
            &git,
            &range("feature", Rev::WorkingTree, DiffMode::MergeBase),
        )
        .unwrap();
    }

    #[test]
    fn an_unborn_head_still_compares_two_explicit_refs() {
        let git = FakeGit {
            refs: &["feature"],
            local_main_exists: true,
            no_commits: true,
            ..Default::default()
        };
        let explicit = range("main", Rev::Ref("feature".into()), DiffMode::MergeBase);
        verify_range(&git, &explicit).unwrap();
        let worktree = range("main", Rev::WorkingTree, DiffMode::MergeBase);
        let err = verify_range(&git, &worktree).unwrap_err().to_string();
        assert!(err.contains("no commits yet"), "{err}");
        let default_head = range("main", Rev::Ref("HEAD".into()), DiffMode::MergeBase);
        let err = verify_range(&git, &default_head).unwrap_err().to_string();
        assert!(err.contains("no commits yet"), "{err}");
        let err = resolve_base(&FakeGit {
            no_commits: true,
            ..Default::default()
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("no commits yet"), "{err}");
    }

    #[test]
    fn an_empty_repository_has_nothing_to_review() {
        let git = FakeGit {
            no_commits: true,
            ..Default::default()
        };
        let err = ensure_has_commits(&git).unwrap_err().to_string();
        assert!(err.contains("no commits yet"), "{err}");
        ensure_has_commits(&FakeGit::default()).unwrap();
    }

    #[test]
    fn a_missing_merge_base_suggests_full_history() {
        let git = FakeGit {
            no_merge_base: true,
            ..Default::default()
        };
        let three_dot = range("origin/main", Rev::Ref("HEAD".into()), DiffMode::MergeBase);
        let err = base_rev(&git, &three_dot).unwrap_err().to_string();
        assert!(err.contains("share no merge base"), "{err}");
        assert!(err.contains("fetch-depth: 0"), "{err}");
        assert!(err.contains("`origin/main..HEAD`"), "{err}");
        let two_dot = range("origin/main", Rev::Ref("HEAD".into()), DiffMode::Direct);
        assert_eq!(
            base_rev(&git, &two_dot).unwrap(),
            Rev::Ref("origin/main".into())
        );
    }

    #[test]
    fn parse_range_splits_two_and_three_dot() {
        assert_eq!(
            parse_range("a..b"),
            (Some("a"), Some("b"), DiffMode::Direct)
        );
        assert_eq!(
            parse_range("a...b"),
            (Some("a"), Some("b"), DiffMode::MergeBase)
        );
        assert_eq!(
            parse_range("main"),
            (Some("main"), None, DiffMode::MergeBase)
        );
        assert_eq!(
            parse_range("main.."),
            (Some("main"), None, DiffMode::Direct)
        );
        assert_eq!(
            parse_range("..feature"),
            (None, Some("feature"), DiffMode::Direct)
        );
        assert_eq!(
            parse_range("...feature"),
            (None, Some("feature"), DiffMode::MergeBase)
        );
    }

    #[test]
    fn resolve_range_defaults_missing_sides() {
        let git = FakeGit {
            main_exists: true,
            ..Default::default()
        };
        assert_eq!(
            resolve_range(&git, None, false).unwrap(),
            RefRange {
                base: "origin/main".into(),
                head: Rev::Ref("HEAD".into()),
                mode: DiffMode::MergeBase,
            }
        );
        assert_eq!(
            resolve_range(&git, Some("v1.0..v2.0"), false).unwrap(),
            RefRange {
                base: "v1.0".into(),
                head: Rev::Ref("v2.0".into()),
                mode: DiffMode::Direct,
            }
        );
        assert_eq!(
            resolve_range(&git, Some("release"), false).unwrap(),
            RefRange {
                base: "release".into(),
                head: Rev::Ref("HEAD".into()),
                mode: DiffMode::MergeBase,
            }
        );
        // An empty base side falls back to the resolved default base.
        assert_eq!(
            resolve_range(&git, Some("...feature"), false).unwrap(),
            RefRange {
                base: "origin/main".into(),
                head: Rev::Ref("feature".into()),
                mode: DiffMode::MergeBase,
            }
        );
    }

    #[test]
    fn worktree_flag_sets_the_head_side() {
        let git = FakeGit {
            main_exists: true,
            ..Default::default()
        };
        assert_eq!(
            resolve_range(&git, None, true).unwrap(),
            RefRange {
                base: "origin/main".into(),
                head: Rev::WorkingTree,
                mode: DiffMode::MergeBase,
            }
        );
        assert_eq!(
            resolve_range(&git, Some("release"), true).unwrap(),
            RefRange {
                base: "release".into(),
                head: Rev::WorkingTree,
                mode: DiffMode::MergeBase,
            }
        );
        // An explicit head cannot be combined with --worktree.
        assert!(resolve_range(&git, Some("main..feature"), true).is_err());
    }

    #[test]
    fn prefers_origin_head_over_the_named_fallbacks() {
        let git = FakeGit {
            origin_head: Some("origin/develop"),
            refs: &["origin/develop"],
            main_exists: true,
            ..FakeGit::default()
        };
        assert_eq!(resolve_base(&git).unwrap(), "origin/develop");
    }

    #[test]
    fn a_dangling_origin_head_falls_back_to_origin_main() {
        let git = FakeGit {
            origin_head: Some("origin/deleted"),
            main_exists: true,
            ..FakeGit::default()
        };
        assert_eq!(resolve_base(&git).unwrap(), "origin/main");
    }

    #[test]
    fn pr_base_takes_a_bare_base_or_the_default() {
        let git = FakeGit {
            origin_head: Some("origin/develop"),
            refs: &["origin/develop"],
            ..FakeGit::default()
        };
        assert_eq!(pr_base(&git, Some("release/x")).unwrap(), "release/x");
        assert_eq!(pr_base(&git, Some("release/x...")).unwrap(), "release/x");
        assert_eq!(pr_base(&git, None).unwrap(), "origin/develop");
        assert_eq!(pr_base(&git, Some("")).unwrap(), "origin/develop");
        for range in ["a..b", "a...b", "a..", "..b"] {
            let err = pr_base(&git, Some(range)).unwrap_err().to_string();
            assert!(err.contains("bare base"), "{range}: {err}");
        }
    }

    #[test]
    fn prefers_origin_main_over_master() {
        let git = FakeGit {
            main_exists: true,
            master_exists: true,
            ..Default::default()
        };
        assert_eq!(resolve_base(&git).unwrap(), "origin/main");
    }

    #[test]
    fn added_file_renders_all_items_as_added() {
        let mut contents = HashMap::new();
        contents.insert("HEAD:new.go".into(), "package x\nfunc F() {}\n".into());
        let git = FakeGit {
            files: vec![ChangedFile {
                path: PathBuf::from("new.go"),
                status: ChangeStatus::Added,
            }],
            contents,
            ..Default::default()
        };
        assert_eq!(render_all(&git), "new.go\n  + func F() {}\n");
    }

    #[test]
    fn added_file_that_does_not_parse_is_reported() {
        let git = FakeGit {
            files: vec![ChangedFile {
                path: PathBuf::from("broken.go"),
                status: ChangeStatus::Added,
            }],
            contents: HashMap::from([(
                "HEAD:broken.go".into(),
                "package x\nfunc Broken( {\n".into(),
            )]),
            ..Default::default()
        };
        assert_eq!(
            render_all(&git),
            "UNPARSEABLE broken.go\n  absolem could not parse this file; its API surface is unknown\n"
        );
    }

    #[test]
    fn deleted_file_lists_its_items_as_removed() {
        let git = FakeGit {
            files: vec![ChangedFile {
                path: PathBuf::from("gone.go"),
                status: ChangeStatus::Deleted,
            }],
            contents: HashMap::from([(
                "origin/main:gone.go".into(),
                "package x\nfunc F() {}\n".into(),
            )]),
            ..Default::default()
        };
        assert_eq!(render_all(&git), "DELETED gone.go\n  - func F() {}\n");
    }

    #[test]
    fn modified_file_emits_only_shape_changes() {
        let mut contents = HashMap::new();
        contents.insert(
            "origin/main:f.go".into(),
            "package x\nfunc F() {}\nfunc G() {}\n".into(),
        );
        contents.insert(
            "HEAD:f.go".into(),
            "package x\nfunc F(x int) {}\nfunc G() {}\nfunc H() {}\n".into(),
        );
        let git = FakeGit {
            files: vec![ChangedFile {
                path: PathBuf::from("f.go"),
                status: ChangeStatus::Modified,
            }],
            contents,
            ..Default::default()
        };
        assert_eq!(
            render_all(&git),
            "f.go\n  ~ func F(x int) {}\n      was: func F() {}\n  + func H() {}\n"
        );
    }

    #[test]
    fn unsupported_files_are_counted_as_skipped() {
        let registry = Registry::with_defaults().unwrap();
        let changed = ["README.md", "f.go", "lib.rs", "tool.py"].map(|path| ChangedFile {
            path: PathBuf::from(path),
            status: ChangeStatus::Modified,
        });
        let (supported, skipped) = split_supported(&registry, changed.to_vec());
        let paths: Vec<_> = supported.iter().map(|f| f.path.as_path()).collect();
        assert_eq!(paths, [Path::new("f.go"), Path::new("lib.rs")]);
        assert_eq!(skipped, 2);
    }

    #[test]
    fn unsupported_only_change_says_nothing_was_analyzed() {
        let git = FakeGit {
            files: vec![ChangedFile {
                path: PathBuf::from("README.md"),
                status: ChangeStatus::Modified,
            }],
            ..Default::default()
        };
        assert_eq!(
            render_all(&git),
            "No Go or Rust files changed (1 other file skipped).\n"
        );
    }

    #[test]
    fn body_only_change_reports_an_untouched_surface() {
        let mut contents = HashMap::new();
        contents.insert(
            "origin/main:f.go".into(),
            "package x\nfunc F() int { return 1 }\n".into(),
        );
        contents.insert(
            "HEAD:f.go".into(),
            "package x\nfunc F() int { return 2 }\n".into(),
        );
        let git = FakeGit {
            files: vec![ChangedFile {
                path: PathBuf::from("f.go"),
                status: ChangeStatus::Modified,
            }],
            contents,
            ..Default::default()
        };
        assert_eq!(
            render_all(&git),
            "No structural changes — the API surface is untouched.\n"
        );
    }

    #[test]
    fn multiple_files_separated_by_blank_line() {
        let mut contents = HashMap::new();
        contents.insert("HEAD:a.go".into(), "package x\nfunc A() {}\n".into());
        contents.insert("HEAD:b.go".into(), "package x\nfunc B() {}\n".into());
        let git = FakeGit {
            files: vec![
                ChangedFile {
                    path: PathBuf::from("a.go"),
                    status: ChangeStatus::Added,
                },
                ChangedFile {
                    path: PathBuf::from("b.go"),
                    status: ChangeStatus::Added,
                },
            ],
            contents,
            ..Default::default()
        };
        assert_eq!(
            render_all(&git),
            "a.go\n  + func A() {}\n\nb.go\n  + func B() {}\n"
        );
    }

    #[test]
    fn unchanged_file_does_not_emit_separator() {
        let mut contents = HashMap::new();
        contents.insert(
            "origin/main:unchanged.go".into(),
            "package x\nfunc F() int { return 1 }\n".into(),
        );
        contents.insert(
            "HEAD:unchanged.go".into(),
            "package x\nfunc F() int { return 2 }\n".into(),
        );
        contents.insert("HEAD:b.go".into(), "package x\nfunc B() {}\n".into());
        let git = FakeGit {
            files: vec![
                ChangedFile {
                    path: PathBuf::from("unchanged.go"),
                    status: ChangeStatus::Modified,
                },
                ChangedFile {
                    path: PathBuf::from("b.go"),
                    status: ChangeStatus::Added,
                },
            ],
            contents,
            ..Default::default()
        };
        assert_eq!(render_all(&git), "b.go\n  + func B() {}\n");
    }

    #[test]
    fn without_tests_an_added_test_file_leaves_the_review_empty() {
        let git = FakeGit {
            files: vec![ChangedFile {
                path: PathBuf::from("client_test.go"),
                status: ChangeStatus::Added,
            }],
            contents: HashMap::from([(
                "HEAD:client_test.go".into(),
                "package x\nfunc TestClient(t *testing.T) {}\n".into(),
            )]),
            ..Default::default()
        };
        // The flag alone decides: the same file is an ordinary addition
        // without it.
        assert_eq!(
            render_all(&git),
            "client_test.go\n  + func TestClient(t *testing.T) {}\n"
        );
        assert_eq!(
            render_all_with(&git, no_tests()),
            "Only test code changed — 1 file left out of the review (--no-tests).\n"
        );
    }

    #[test]
    fn without_tests_a_mixed_file_whose_change_is_all_tests_is_left_out() {
        let mut contents = HashMap::new();
        contents.insert(
            "origin/main:f.go".into(),
            "package x\nfunc F() {}\nfunc TestF(t *testing.T) {}\n".into(),
        );
        contents.insert(
            "HEAD:f.go".into(),
            "package x\nfunc F() {}\nfunc TestF(t *testing.T) {}\nfunc TestG(t *testing.T) {}\n"
                .into(),
        );
        let git = FakeGit {
            files: vec![ChangedFile {
                path: PathBuf::from("f.go"),
                status: ChangeStatus::Modified,
            }],
            contents,
            ..Default::default()
        };
        assert_eq!(
            render_all_with(&git, no_tests()),
            "Only test code changed — 1 file left out of the review (--no-tests).\n"
        );
    }

    #[test]
    fn without_tests_shows_a_mixed_file_whose_real_surface_moved() {
        let mut contents = HashMap::new();
        contents.insert(
            "origin/main:lib.rs".into(),
            "pub fn connect() {}\n\n#[cfg(test)]\nmod tests {\n    fn helper() {}\n}\n".into(),
        );
        contents.insert(
            "HEAD:lib.rs".into(),
            "pub fn connect() {}\npub fn added() {}\n\n#[cfg(test)]\nmod tests {\n    fn helper() {}\n}\n".into(),
        );
        let git = FakeGit {
            files: vec![ChangedFile {
                path: PathBuf::from("lib.rs"),
                status: ChangeStatus::Modified,
            }],
            contents,
            ..Default::default()
        };
        assert_eq!(
            render_all_with(&git, no_tests()),
            "lib.rs\n  + pub fn added() {}\n"
        );
    }

    #[test]
    fn without_tests_keeps_real_files_beside_test_files() {
        let mut contents = HashMap::new();
        contents.insert("HEAD:a.go".into(), "package x\nfunc A() {}\n".into());
        contents.insert(
            "HEAD:b_test.go".into(),
            "package x\nfunc TestB(t *testing.T) {}\n".into(),
        );
        let git = FakeGit {
            files: vec![
                ChangedFile {
                    path: PathBuf::from("a.go"),
                    status: ChangeStatus::Added,
                },
                ChangedFile {
                    path: PathBuf::from("b_test.go"),
                    status: ChangeStatus::Added,
                },
            ],
            contents,
            ..Default::default()
        };
        assert_eq!(render_all_with(&git, no_tests()), "a.go\n  + func A() {}\n");
    }

    #[test]
    fn editor_prefers_visual_then_editor_skipping_blanks() {
        let s = |v: &str| Some(v.to_owned());
        assert_eq!(choose_editor(s("nvim"), s("vi")), s("nvim"));
        assert_eq!(choose_editor(s("  "), s("code -w")), s("code -w"));
        assert_eq!(choose_editor(None, s("vi")), s("vi"));
        assert_eq!(choose_editor(None, s("")), None);
    }

    #[test]
    fn editor_runs_through_sh_with_location_as_positional_args() {
        let args = editor_sh_args("code -w", Path::new("/r/a b;$(x).go"), Line(7));
        let expected: Vec<OsString> = ["-c", "code -w \"$@\"", "code -w", "+7", "/r/a b;$(x).go"]
            .into_iter()
            .map(OsString::from)
            .collect();
        assert_eq!(args, expected);
    }
}
