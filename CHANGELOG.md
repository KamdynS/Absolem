# Changelog

All notable changes to this project are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.0] - 2026-12-07

### Added

- `--no-tests` leaves test code out of the review: Go `_test.go` files
  and `Test…`/`Benchmark…`/`Fuzz…`/`Example…` functions, Rust files under
  a `tests/` directory and items inside a `#[cfg(test)]` module or
  carrying `#[test]`, `#[tokio::test]`, or `#[rstest]`. Extraction takes
  the choice as an option, so the core, the IR, and every frontend are
  unchanged. A test-only file disappears rather than rendering as an
  empty block, and a review left empty by the flag says the change was
  test code instead of calling the surface untouched; `--json` reports
  the count as `tests_excluded`. Without the flag, nothing changes.
- The TUI navigates resolved edges. With `gopls` on the PATH, `Tab` and
  `gd` follow a Go type reference to the definition the server names —
  another package, or a file outside the reviewed tree (the standard
  library, a dependency), which gets a `↗` row carrying its path and
  line. `gr` inverts the resolved edges before the name index, so a type
  whose name exists in three packages lists only the items that really
  reference it. An edge the server did not resolve keeps the name
  heuristic, and every such row says `(by name)` (`#36`).
- `gd` in the TUI unfolds the cursor row's type references and lands on
  the first definition (`#36`).
- Go's reference graph resolves through your own `gopls`. With it on the
  PATH, `--json` asks the language server where each type reference in
  the review actually points, over a scratch checkout of both refs, and
  reports the definition's path and line under a new per-item `resolved`
  array. The document's `tier` is now `semantic` when every reference
  edge resolved and `syntactic` otherwise, with a `resolution` block
  saying how many did and why not. Without `gopls`, the document is
  unchanged (`#34`).
- A `Resolver` capability and its `Gopls` implementation, speaking the
  Language Server Protocol to `gopls serve` over stdio — one session per
  ref, which answers a lookup in milliseconds where the `gopls
  definition` CLI pays its startup on every one (`#34`).
- Go type parameters are no longer collected as type references; a
  generic function's `T` is a parameter of the item, not a type it uses.
  Rust already behaved this way (`#34`).
- `?` in the TUI unfolds the full keymap over the review, in the same
  order and vocabulary as the footer (`#29`).
- The TUI's title names what it compared and how much moved —
  `3 files · +2 ~4 -1 · origin/main...HEAD` (`#29`).
- A removed composite keeps the members it took with it, one level
  down, so a deleted type shows its fields, variants, and methods
  (`#30`).
- Rust items declared inside an inline `mod { … }` block are extracted
  under the module path Rust names them by (`inner::Thing`) and render
  inside the module's braces. The module is an item of its own, so one
  added or removed shows as such (`#33`).

### Changed

- Every rendered line is now the source line at that ref, verbatim.
  Composites carry the braces the file writes, an `impl` member renders
  under its `impl` header instead of a `<Type as Trait>::` prefix, and
  an elided body is a dimmed `…` row. The synthesized single-line
  signature is gone from all four frontends; `--json`'s `signature`
  carries the verbatim declaration text instead (schema unchanged)
  (`#31`).

### Fixed

- A Rust file that takes a reference to a binding named `raw` — `&raw`,
  `&raw[0..4]` — parses and reviews instead of reporting as unparseable.
  The grammar looks past `&raw` before deciding it starts a raw-pointer
  expression. Absolem carries tree-sitter-rust 0.24.2 for it, which needs
  tree-sitter 0.25 (`#37`).

## [0.1.0] - 2026-12-07

### Added

- Go and Rust producers at the syntactic tier: in-process tree-sitter
  grammars, member-level extraction of struct fields, enum variants, and
  interface or trait methods (`#1`, `#4`, `#6`).
- Four frontends over one `ChangeSet` — interactive TUI, plain text, JSON,
  and markdown (`#3`, `#6`).
- Vim normal-mode navigation in the TUI: counts, `{`/`}`, `/` search with
  `n`/`N`, `H`/`M`/`L`, and `zt`/`zz`/`zb` (`#5`).
- `Tab` expands the types the current row references, one level per press,
  and `gr` lists every item whose signature uses the current type (`#6`,
  `#9`).
- `--worktree` reviews uncommitted work, `--pr N` fetches and reviews a
  forge PR or MR by number, and absolem runs from any directory inside the
  repository (`#8`, `#19`).
- A deleted file lists every item it removed, rather than only the file
  header (`#15`).
- `--json` schema v3, carrying review metadata alongside the change and
  documented field by field with its compatibility promise in
  [`docs/JSON.md`](docs/JSON.md) (`#16`).
- `--markdown` writes a ready-to-post CI comment: a hidden marker to update
  in place, `<details>` folding, and truncation under GitHub's
  65,536-character limit (`#17`).

### Changed

- The default base is the branch `origin/HEAD` points at, falling back to a
  local `main` or `master` without a remote; `--pr N` takes an explicit base
  as a second argument (`#8`, `#19`).
- The review paints at once. The type index at head is built in the
  background, so a `Tab` pressed before it is ready waits for it instead of
  holding back the paint (`#13`).

### Fixed

- Refs are validated before git sees them: a typo, or anything that looks
  like a flag, is a plain "not a commit" error instead of an argument to git
  (`#12`).
- A change touching no supported file reports that, rather than vouching for
  a surface it never looked at (`#14`).
- A changed file tree-sitter cannot parse is reported as unparseable, not as
  an untouched surface (`#26`).
- The editor runs through `sh`, so `EDITOR="code -w"` works (`#18`).
- Worktree and rename review at the git edge, caught by the end-to-end suite
  (`#10`).
