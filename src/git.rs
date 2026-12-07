//! The `GitRepo` capability and its real shell-out-to-`git` implementation.

// The git edge: the only place that spawns `git` or reads the worktree. Every
// other module takes the capability instead (docs/STYLE.md §3).
#![allow(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    reason = "this module is the git capability's real implementation"
)]

use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, thiserror::Error)]
pub(crate) enum GitError {
    #[error("failed to spawn git: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("git exited with status {status}: {stderr}")]
    GitFailed { status: i32, stderr: String },
    #[error("the commits share no history")]
    NoMergeBase,
    #[error("unexpected git output: {0}")]
    UnexpectedOutput(String),
    #[error("failed to read {path} from the working tree: {reason}")]
    WorktreeRead { path: String, reason: String },
}

/// A reviewable state of the tree: a committed ref, or the working tree
/// as it sits on disk, uncommitted changes and all. Only the head side
/// of a review may be the working tree — the base is always a ref.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Rev {
    Ref(String),
    WorkingTree,
}

impl fmt::Display for Rev {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ref(name) => name.fmt(f),
            Self::WorkingTree => "worktree".fmt(f),
        }
    }
}

impl fmt::Display for RefRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let dots = match self.mode {
            DiffMode::MergeBase => "...",
            DiffMode::Direct => "..",
        };
        write!(f, "{}{dots}{}", self.base, self.head)
    }
}

/// How the two refs of a review are compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiffMode {
    /// Three-dot: changes since the merge base — what GitHub/GitLab show
    /// on a PR, and the default.
    MergeBase,
    /// Two-dot: a direct tree-to-tree diff between the refs.
    Direct,
}

/// The two sides under review, plus the semantics for comparing them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RefRange {
    pub(crate) base: String,
    pub(crate) head: Rev,
    pub(crate) mode: DiffMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChangedFile {
    pub(crate) path: PathBuf,
    pub(crate) status: ChangeStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ChangeStatus {
    Added,
    Modified,
    Deleted,
    /// Git recognized the same file moved; `from` is where the base
    /// side's content lives. The review reads the old path but keys
    /// items by the new one, so a rename-plus-tweak diffs as a tweak.
    Renamed {
        from: PathBuf,
    },
}

pub(crate) trait GitRepo {
    /// Returns true if `ref_name` resolves to a commit. Picks the
    /// default base, and validates every user-supplied side before any
    /// other git call sees it.
    fn ref_exists(&self, ref_name: &str) -> Result<bool, GitError>;

    /// The branch `origin/HEAD` points at, e.g. `origin/develop` —
    /// origin's default branch as of the clone or the last
    /// `git remote set-head`. `None` when origin/HEAD is not set.
    fn origin_head(&self) -> Result<Option<String>, GitError>;

    /// Files changed across `range`, honoring its two-dot/three-dot
    /// semantics.
    fn changed_files(&self, range: &RefRange) -> Result<Vec<ChangedFile>, GitError>;

    /// The merge base of two refs. Three-dot reviews read base content
    /// here, so work that landed on base after the branch point is not
    /// misattributed to the branch. Fails with `NoMergeBase` when the
    /// refs share no history — or none that a shallow clone holds.
    fn merge_base(&self, a: &str, b: &str) -> Result<String, GitError>;

    /// Read the contents of `path` at `rev` — a committed ref or the
    /// working tree.
    fn read_at(&self, rev: &Rev, path: &Path) -> Result<String, GitError>;

    /// Read every path at `rev`, in order; a path that is not a file
    /// there comes back `None`. For bulk reads like the type index,
    /// where one subprocess per file would dominate the run time.
    fn read_many(&self, rev: &Rev, paths: &[PathBuf]) -> Result<Vec<Option<String>>, GitError>;

    /// Every file in the tree at `rev`, repo-relative. Feeds the
    /// head-wide type index that resolves `TypeRef`s by name.
    fn ls_files(&self, rev: &Rev) -> Result<Vec<PathBuf>, GitError>;

    /// Fetch the head of forge pull/merge request `number` from origin
    /// and return a rev that resolves to it.
    fn fetch_pr_head(&self, number: u32) -> Result<String, GitError>;
}

/// The ref a forge publishes a PR/MR head under, chosen from the origin
/// URL: GitLab uses `refs/merge-requests/`, GitHub (and the Gitea
/// family) use `refs/pull/`.
fn pr_refspec(origin_url: &str, number: u32) -> String {
    if origin_url.contains("gitlab") {
        format!("refs/merge-requests/{number}/head")
    } else {
        format!("refs/pull/{number}/head")
    }
}

pub(crate) struct RealGit {
    repo_dir: PathBuf,
}

impl RealGit {
    pub(crate) fn new(repo_dir: impl Into<PathBuf>) -> Self {
        Self {
            repo_dir: repo_dir.into(),
        }
    }

    /// The repository's top-level directory. Everything downstream —
    /// diff paths, file reads, editor jumps — is repo-root-relative, so
    /// the composition root re-homes here before any other git call.
    pub(crate) fn toplevel(&self) -> Result<PathBuf, GitError> {
        Ok(PathBuf::from(
            self.run_checked(&["rev-parse", "--show-toplevel"])?.trim(),
        ))
    }

    fn run(&self, args: &[&str]) -> Result<std::process::Output, GitError> {
        Ok(Command::new("git")
            .args(args)
            .current_dir(&self.repo_dir)
            .output()?)
    }

    fn run_checked(&self, args: &[&str]) -> Result<String, GitError> {
        let output = self.run(args)?;
        if !output.status.success() {
            return Err(failure(&output));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

impl GitRepo for RealGit {
    fn ref_exists(&self, ref_name: &str) -> Result<bool, GitError> {
        Ok(self
            .run(&[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &format!("{ref_name}^{{commit}}"),
            ])?
            .status
            .success())
    }

    fn origin_head(&self) -> Result<Option<String>, GitError> {
        let output = self.run(&[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ])?;
        // `--quiet` makes "not set" exit 1 silently; anything else is a
        // real failure.
        match output.status.code() {
            Some(0) => Ok(Some(
                String::from_utf8_lossy(&output.stdout).trim().to_owned(),
            )),
            Some(1) => Ok(None),
            _ => Err(failure(&output)),
        }
    }

    fn changed_files(&self, range: &RefRange) -> Result<Vec<ChangedFile>, GitError> {
        let range_arg = match (&range.head, range.mode) {
            (Rev::Ref(head), DiffMode::MergeBase) => format!("{}...{}", range.base, head),
            (Rev::Ref(head), DiffMode::Direct) => format!("{}..{}", range.base, head),
            // A single rev diffs against the working tree. Git's
            // three-dot grammar never reaches the worktree — an omitted
            // side means HEAD — so the merge base is resolved here and
            // used in the single-rev form.
            (Rev::WorkingTree, DiffMode::Direct) => range.base.clone(),
            (Rev::WorkingTree, DiffMode::MergeBase) => self.merge_base(&range.base, "HEAD")?,
        };
        let raw = self.run_checked(&[
            "diff",
            "--name-status",
            "-z",
            "--end-of-options",
            &range_arg,
        ])?;
        let mut files = parse_name_status(&raw)?;
        // `git diff` never reports untracked files, but a brand-new
        // uncommitted file is exactly what a working-tree review is for.
        if range.head == Rev::WorkingTree {
            let untracked =
                self.run_checked(&["ls-files", "--others", "--exclude-standard", "-z"])?;
            files.extend(
                untracked
                    .split('\0')
                    .filter(|s| !s.is_empty())
                    .map(|path| ChangedFile {
                        path: PathBuf::from(path),
                        status: ChangeStatus::Added,
                    }),
            );
        }
        Ok(files)
    }

    fn merge_base(&self, a: &str, b: &str) -> Result<String, GitError> {
        let output = self.run(&["merge-base", "--end-of-options", a, b])?;
        // Exit 1 with no output is git's "no common ancestor"; bad refs
        // exit 128 and stay ordinary failures.
        if output.status.code() == Some(1) && output.stdout.is_empty() {
            return Err(GitError::NoMergeBase);
        }
        if !output.status.success() {
            return Err(failure(&output));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    fn read_at(&self, rev: &Rev, path: &Path) -> Result<String, GitError> {
        match rev {
            Rev::Ref(name) => {
                let spec = format!("{}:{}", name, path.display());
                self.run_checked(&["show", "--end-of-options", &spec])
            }
            Rev::WorkingTree => {
                // Committed reads decode `git show` output lossily, so a
                // working-tree file that is not valid UTF-8 is read the
                // same way: replacement characters, not an aborted run.
                let bytes = std::fs::read(self.repo_dir.join(path)).map_err(|e| {
                    GitError::WorktreeRead {
                        path: path.display().to_string(),
                        reason: e.to_string(),
                    }
                })?;
                Ok(String::from_utf8_lossy(&bytes).into_owned())
            }
        }
    }

    /// A committed ref is read through one `git cat-file --batch`. The
    /// rev travels on stdin, never as an argument, so it cannot be taken
    /// for an option; a path with a newline would break the line
    /// protocol and is skipped as unreadable.
    fn read_many(&self, rev: &Rev, paths: &[PathBuf]) -> Result<Vec<Option<String>>, GitError> {
        let Rev::Ref(name) = rev else {
            return Ok(paths.iter().map(|p| self.read_at(rev, p).ok()).collect());
        };
        let specs: Vec<Option<String>> = paths
            .iter()
            .map(|p| format!("{name}:{}", p.display()))
            .map(|spec| (!spec.contains('\n')).then_some(spec))
            .collect();
        let mut requests = String::new();
        for spec in specs.iter().flatten() {
            requests.push_str(spec);
            requests.push('\n');
        }
        let mut child = Command::new("git")
            .args(["cat-file", "--batch"])
            .current_dir(&self.repo_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(GitError::UnexpectedOutput(
                "cat-file pipes unavailable".into(),
            ));
        };
        // Written from a second thread: git answers while it reads, and
        // a full stdout pipe would otherwise stall both sides.
        let parsed = std::thread::scope(|s| {
            s.spawn(move || stdin.write_all(requests.as_bytes()));
            parse_batch(BufReader::new(stdout), specs.iter().flatten().count())
        });
        let status = child.wait()?;
        let mut blobs = parsed?.into_iter();
        if !status.success() {
            return Err(GitError::GitFailed {
                status: status.code().unwrap_or(-1),
                stderr: "cat-file --batch failed".into(),
            });
        }
        Ok(specs
            .iter()
            .map(|spec| spec.as_ref().and_then(|_| blobs.next().flatten()))
            .collect())
    }

    fn ls_files(&self, rev: &Rev) -> Result<Vec<PathBuf>, GitError> {
        let raw = match rev {
            Rev::Ref(name) => self.run_checked(&[
                "ls-tree",
                "-r",
                "--name-only",
                "-z",
                "--end-of-options",
                name,
            ])?,
            Rev::WorkingTree => self.run_checked(&[
                "ls-files",
                "--cached",
                "--others",
                "--exclude-standard",
                "-z",
            ])?,
        };
        Ok(raw
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect())
    }

    fn fetch_pr_head(&self, number: u32) -> Result<String, GitError> {
        let origin = self.run_checked(&["remote", "get-url", "origin"])?;
        let refspec = pr_refspec(origin.trim(), number);
        self.run_checked(&["fetch", "origin", &refspec])?;
        Ok("FETCH_HEAD".to_owned())
    }
}

fn failure(output: &std::process::Output) -> GitError {
    GitError::GitFailed {
        status: output.status.code().unwrap_or(-1),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    }
}

/// Parses `count` responses from `git cat-file --batch`: a found
/// object is `<oid> <type> <size>\n<content>\n`, anything else one
/// line ending in `missing` or `ambiguous`. Only blobs are files.
fn parse_batch(mut out: impl BufRead, count: usize) -> Result<Vec<Option<String>>, GitError> {
    let mut contents = Vec::with_capacity(count);
    let mut header = Vec::new();
    for _ in 0..count {
        header.clear();
        if out.read_until(b'\n', &mut header)? == 0 {
            return Err(GitError::UnexpectedOutput(
                "cat-file --batch ended early".into(),
            ));
        }
        let header = String::from_utf8_lossy(&header);
        let mut fields = header.trim_end().rsplitn(3, ' ');
        let (Some(size), Some(kind)) = (fields.next(), fields.next()) else {
            contents.push(None);
            continue;
        };
        let Ok(size) = size.parse::<usize>() else {
            contents.push(None);
            continue;
        };
        let mut body = vec![0; size + 1];
        out.read_exact(&mut body)?;
        body.pop();
        contents.push((kind == "blob").then(|| String::from_utf8_lossy(&body).into_owned()));
    }
    Ok(contents)
}

/// Parses `git diff --name-status -z` output. With `-z`, fields are
/// NUL-separated and unquoted. For `A`/`M`/`D`/`T`: `STATUS\0PATH\0`.
/// For `R`/`C`: `R<score>\0OLD_PATH\0NEW_PATH\0`. A rename keeps its
/// old path so the base side can be read from where it lived; a copy's
/// new path simply did not exist at base, so it reviews as added.
fn parse_name_status(output: &str) -> Result<Vec<ChangedFile>, GitError> {
    let mut result = Vec::new();
    let mut fields = output.split('\0').filter(|s| !s.is_empty());
    while let Some(status_field) = fields.next() {
        let first = status_field
            .chars()
            .next()
            .ok_or_else(|| GitError::UnexpectedOutput("empty status field".into()))?;

        let (status, path) = match first {
            'A' => (ChangeStatus::Added, fields.next()),
            'M' | 'T' => (ChangeStatus::Modified, fields.next()),
            'D' => (ChangeStatus::Deleted, fields.next()),
            'R' => {
                let from = fields.next().ok_or_else(|| {
                    GitError::UnexpectedOutput("rename entry missing its old path".into())
                })?;
                (
                    ChangeStatus::Renamed {
                        from: PathBuf::from(from),
                    },
                    fields.next(),
                )
            }
            'C' => {
                let _old = fields.next();
                (ChangeStatus::Added, fields.next())
            }
            _ => {
                let _ = fields.next();
                continue;
            }
        };

        let path = path.ok_or_else(|| {
            GitError::UnexpectedOutput(format!("missing path after status {status_field:?}"))
        })?;
        result.push(ChangedFile {
            path: PathBuf::from(path),
            status,
        });
    }
    Ok(result)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn range_display_matches_its_diff_mode() {
        let range = |mode| RefRange {
            base: "main".into(),
            head: Rev::Ref("feature".into()),
            mode,
        };
        assert_eq!(range(DiffMode::MergeBase).to_string(), "main...feature");
        assert_eq!(range(DiffMode::Direct).to_string(), "main..feature");
    }

    #[test]
    fn parses_added_modified_deleted() {
        let input = "M\0foo.go\0A\0bar.go\0D\0baz.go\0";
        let files = parse_name_status(input).unwrap();
        assert_eq!(
            files,
            vec![
                ChangedFile {
                    path: "foo.go".into(),
                    status: ChangeStatus::Modified
                },
                ChangedFile {
                    path: "bar.go".into(),
                    status: ChangeStatus::Added
                },
                ChangedFile {
                    path: "baz.go".into(),
                    status: ChangeStatus::Deleted
                },
            ]
        );
    }

    #[test]
    fn parses_rename_with_its_old_path_and_copy_as_added() {
        let input = "R100\0old.go\0new.go\0C75\0src.go\0copy.go\0M\0other.go\0";
        let files = parse_name_status(input).unwrap();
        assert_eq!(
            files,
            vec![
                ChangedFile {
                    path: "new.go".into(),
                    status: ChangeStatus::Renamed {
                        from: "old.go".into()
                    }
                },
                ChangedFile {
                    path: "copy.go".into(),
                    status: ChangeStatus::Added
                },
                ChangedFile {
                    path: "other.go".into(),
                    status: ChangeStatus::Modified
                },
            ]
        );
    }

    #[test]
    fn empty_input_yields_empty_list() {
        assert_eq!(parse_name_status("").unwrap(), []);
    }

    #[test]
    fn parses_batch_blobs_and_skips_missing_and_non_blobs() {
        let out = "aaa blob 5\nhello\nHEAD:gone.go missing\nbbb tree 3\nxyz\nccc blob 0\n\n";
        assert_eq!(
            parse_batch(out.as_bytes(), 4).unwrap(),
            vec![Some("hello".into()), None, None, Some(String::new())]
        );
    }

    #[test]
    fn batch_cut_short_is_an_error() {
        assert!(parse_batch(&b"aaa blob 5\nhello\n"[..], 2).is_err());
        assert!(parse_batch(&b"aaa blob 9\nhello\n"[..], 1).is_err());
    }

    #[test]
    fn pr_refspec_follows_the_forge() {
        assert_eq!(
            pr_refspec("https://github.com/acme/widgets.git", 7),
            "refs/pull/7/head"
        );
        assert_eq!(
            pr_refspec("git@gitlab.com:acme/widgets.git", 7),
            "refs/merge-requests/7/head"
        );
        assert_eq!(
            pr_refspec("https://gitlab.example.com/acme/widgets.git", 12),
            "refs/merge-requests/12/head"
        );
    }
}
