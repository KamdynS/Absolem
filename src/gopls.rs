//! Go's semantic tier: type references resolved through the user's
//! `gopls`.
//!
//! A language server answers about a tree on disk, so each side of a
//! review is checked out into a scratch directory under the system temp
//! dir — every file a Go module needs, read through `GitRepo`, written
//! here, removed on drop. The user's checkout is never touched, and the
//! same two refs produce the same scratch tree, which is what keeps
//! resolution extraction-side rather than navigation.
//!
//! Modules are taken as the repository writes them: `go.mod`, `go.sum`,
//! `go.work` and the `.go` files are copied, so a single-module repo, a
//! monorepo of nested modules, and a workspace all behave the way they
//! do for the user. A tree with no `go.mod` is not a module and reports
//! that; dependencies resolve through the user's own module cache, so a
//! module whose deps were never downloaded degrades to the displayed
//! tier rather than reaching the network on its behalf.
//!
//! This is the second language-tooling edge, after `git.rs`: it writes
//! its scratch tree and runs `gopls` because that is what the capability
//! *is*. The review code above only sees a `Resolver`.

#![allow(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    reason = "Go's tooling edge: writes a scratch checkout and runs the user's gopls"
)]

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::git::{GitRepo, Rev};
use crate::item::{Definition, Line, Position};
use crate::lsp::{self, Location, LspError, Server};
use crate::resolve::{ResolveError, Resolver, Shortfall};

/// The user's Go language server, by the name it is installed under.
const PROGRAM: &str = "gopls";

/// How many files a scratch checkout will write before giving up. A
/// review that cannot afford the checkout reports the syntactic tier
/// instead of stalling on the first frame of anything.
const MAX_FILES: usize = 20_000;

/// A resolver over one ref's tree: a scratch checkout of the module and
/// a `gopls` session reading it.
pub(crate) struct Gopls {
    root: PathBuf,
    /// Holds the scratch directory so it is removed with the resolver.
    _checkout: Checkout,
    server: Server,
    /// Each file's lines, for turning a byte column into the UTF-16
    /// character a protocol position counts.
    lines: HashMap<PathBuf, Vec<String>>,
}

impl Gopls {
    /// Checks `rev` out into a scratch directory and starts `gopls` over
    /// it. Fails with the reason the semantic tier is out of reach —
    /// no server, no module, a tree too large — none of which is fatal
    /// to the review.
    pub(crate) fn open(git: &impl GitRepo, rev: &Rev) -> Result<Self, Shortfall> {
        let paths = git
            .ls_files(rev)
            .map_err(|e| Shortfall::Failed(e.to_string()))?;
        let module: Vec<PathBuf> = paths.into_iter().filter(|p| module_file(p)).collect();
        if !module
            .iter()
            .any(|p| p.file_name() == Some(OsStr::new("go.mod")))
        {
            return Err(Shortfall::NoModule);
        }
        if module.len() > MAX_FILES {
            return Err(Shortfall::TooLarge);
        }
        // Before checking the tree out: writing thousands of files for a
        // machine that has no server to read them would be pure waste.
        probe()?;
        let contents = git
            .read_many(rev, &module)
            .map_err(|e| Shortfall::Failed(e.to_string()))?;
        let checkout = Checkout::create()?;
        for (path, content) in module.iter().zip(contents) {
            if let Some(content) = content {
                checkout.write(path, &content)?;
            }
        }
        let server = Server::start(PROGRAM, checkout.root()).map_err(|e| match e {
            LspError::Missing { .. } => Shortfall::ServerMissing,
            LspError::TimedOut => Shortfall::TimedOut,
            other => Shortfall::Failed(other.to_string()),
        })?;
        Ok(Self {
            root: checkout.root().to_path_buf(),
            _checkout: checkout,
            server,
            lines: HashMap::new(),
        })
    }
}

impl Resolver for Gopls {
    fn definition(
        &mut self,
        file: &Path,
        at: Position,
    ) -> Result<Option<Definition>, ResolveError> {
        let absolute = self.root.join(file);
        let character = self.character(&absolute, at)?;
        let uri =
            lsp::file_uri(&absolute).map_err(|e| ResolveError::Failed(describe(&absolute, &e)))?;
        let Some(location) = self
            .server
            .definition(&uri, at.line, character)
            .map_err(server_error)?
        else {
            return Ok(None);
        };
        let path = lsp::uri_path(&location.uri)
            .map_err(|e| ResolveError::Failed(describe(&absolute, &e)))?;
        Ok(definition_of(
            &self.root, file, at, character, &location, path,
        ))
    }
}

impl Gopls {
    /// The UTF-16 character offset of `at`'s byte column in its line,
    /// which is the position form the protocol counts in.
    fn character(&mut self, file: &Path, at: Position) -> Result<u64, ResolveError> {
        if let std::collections::hash_map::Entry::Vacant(slot) =
            self.lines.entry(file.to_path_buf())
        {
            let content = std::fs::read_to_string(file).map_err(|e| {
                ResolveError::Failed(format!("could not read {}: {e}", file.display()))
            })?;
            slot.insert(content.split('\n').map(str::to_owned).collect());
        }
        let lines = self.lines.get(file).ok_or_else(|| {
            ResolveError::Failed(format!("no lines cached for {}", file.display()))
        })?;
        let line = usize::try_from(at.line).unwrap_or(usize::MAX);
        let text = lines.get(line.saturating_sub(1)).ok_or_else(|| {
            ResolveError::Failed(format!("{} has no line {line}", file.display()))
        })?;
        utf16_column(text, at.column).ok_or_else(|| {
            ResolveError::Failed(format!(
                "column {} of {}:{} is not a character boundary",
                at.column,
                file.display(),
                at.line
            ))
        })
    }
}

/// The definition a location names, as the IR records it: repo-relative
/// when it lands inside the checkout, the server's own path when it lands
/// outside it (the standard library, a dependency). A location that is
/// the reference itself is not a definition — `gopls` echoes the
/// reference's own position back for a name whose type it could not work
/// out. A definition written on the same line is still a definition,
/// which is why the column is compared and not just the line.
fn definition_of(
    root: &Path,
    file: &Path,
    at: Position,
    character: u64,
    location: &Location,
    path: PathBuf,
) -> Option<Definition> {
    let echoed = path == root.join(file)
        && location.line == at.line
        && u64::from(location.column) == character + 1;
    if echoed {
        return None;
    }
    let relative = path.strip_prefix(root).map(Path::to_path_buf);
    let path = relative.unwrap_or(path);
    Some(Definition {
        path,
        line: Line(location.line),
    })
}

/// `at.column` (1-based bytes) as a UTF-16 offset, `None` when the byte
/// column does not sit on a character boundary.
fn utf16_column(line: &str, byte_column: u32) -> Option<u64> {
    let index = usize::try_from(byte_column.checked_sub(1)?).ok()?;
    let prefix = line.get(..index)?;
    Some(prefix.encode_utf16().count() as u64)
}

/// Whether a Go module needs this file to type-check.
fn module_file(path: &Path) -> bool {
    let name = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
    if matches!(name, "go.mod" | "go.sum" | "go.work" | "go.work.sum") {
        return true;
    }
    if path.ends_with("vendor/modules.txt") {
        return true;
    }
    path.extension() == Some(OsStr::new("go"))
}

/// Runs `gopls version`, so a missing or broken install is found before
/// the scratch checkout is written.
fn probe() -> Result<(), Shortfall> {
    match Command::new(PROGRAM).arg("version").output() {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(Shortfall::Failed(format!(
            "`{PROGRAM} version` exited with {}",
            output.status
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(Shortfall::ServerMissing),
        Err(e) => Err(Shortfall::Failed(format!("could not run `{PROGRAM}`: {e}"))),
    }
}

fn describe(path: &Path, error: &LspError) -> String {
    format!("{}: {error}", path.display())
}

fn server_error(error: LspError) -> ResolveError {
    match error {
        LspError::TimedOut => ResolveError::TimedOut,
        other => ResolveError::Failed(other.to_string()),
    }
}

/// A scratch directory holding one ref's module files, removed when the
/// resolver goes away.
struct Checkout {
    root: PathBuf,
}

impl Checkout {
    fn create() -> Result<Self, Shortfall> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let unique = format!(
            "absolem-gopls-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let root = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&root)
            .map_err(|e| Shortfall::Failed(format!("could not create {}: {e}", root.display())))?;
        Ok(Self { root })
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn write(&self, path: &Path, content: &str) -> Result<(), Shortfall> {
        let full = self.root.join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                Shortfall::Failed(format!("could not create {}: {e}", parent.display()))
            })?;
        }
        std::fs::write(&full, content)
            .map_err(|e| Shortfall::Failed(format!("could not write {}: {e}", full.display())))
    }
}

impl Drop for Checkout {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_module_is_the_go_files_and_its_module_files() {
        for path in [
            "go.mod",
            "api/go.sum",
            "go.work",
            "go.work.sum",
            "pkg/client.go",
            "vendor/modules.txt",
        ] {
            assert!(module_file(Path::new(path)), "{path} belongs to the module");
        }
        for path in ["README.md", "cmd/main.rs", "assets/logo.png", "notes.txt"] {
            assert!(!module_file(Path::new(path)), "{path} does not");
        }
    }

    #[test]
    fn an_in_repo_definition_is_repo_relative() {
        let root = Path::new("/scratch");
        let found = definition_of(
            root,
            Path::new("client.go"),
            Position {
                line: 4,
                column: 20,
            },
            19,
            &Location {
                uri: "file:///scratch/store/store.go".into(),
                line: 7,
                column: 6,
            },
            PathBuf::from("/scratch/store/store.go"),
        );
        assert_eq!(
            found,
            Some(Definition {
                path: PathBuf::from("store/store.go"),
                line: Line(7),
            })
        );
    }

    #[test]
    fn a_definition_outside_the_repo_keeps_its_own_path() {
        let root = Path::new("/scratch");
        let found = definition_of(
            root,
            Path::new("client.go"),
            Position {
                line: 4,
                column: 20,
            },
            19,
            &Location {
                uri: "file:///goroot/src/io/io.go".into(),
                line: 86,
                column: 6,
            },
            PathBuf::from("/goroot/src/io/io.go"),
        );
        assert_eq!(
            found,
            Some(Definition {
                path: PathBuf::from("/goroot/src/io/io.go"),
                line: Line(86),
            })
        );
    }

    #[test]
    fn a_location_that_is_the_reference_itself_is_not_a_definition() {
        let root = Path::new("/scratch");
        assert_eq!(
            definition_of(
                root,
                Path::new("client.go"),
                Position {
                    line: 4,
                    column: 20,
                },
                19,
                &Location {
                    uri: "file:///scratch/client.go".into(),
                    line: 4,
                    column: 20,
                },
                PathBuf::from("/scratch/client.go"),
            ),
            None
        );
    }

    #[test]
    fn a_definition_on_the_same_line_is_still_a_definition() {
        let root = Path::new("/scratch");
        let found = definition_of(
            root,
            Path::new("client.go"),
            Position {
                line: 4,
                column: 20,
            },
            19,
            &Location {
                uri: "file:///scratch/client.go".into(),
                line: 4,
                column: 6,
            },
            PathBuf::from("/scratch/client.go"),
        );
        assert_eq!(
            found,
            Some(Definition {
                path: PathBuf::from("client.go"),
                line: Line(4),
            })
        );
    }

    #[test]
    fn byte_columns_become_utf16_offsets() {
        // `func Ünïcode(cfg Config)`: `Config` starts at byte column 20.
        assert_eq!(utf16_column("func Ünïcode(cfg Config)", 20), Some(17));
        assert_eq!(utf16_column("type Config struct", 6), Some(5));
        // Byte column 2 lands inside `Ü`'s two bytes.
        assert_eq!(utf16_column("Ünïcode", 2), None);
        assert_eq!(utf16_column("Ünïcode", 3), Some(1));
        assert_eq!(utf16_column("anything", 0), None);
    }
}
