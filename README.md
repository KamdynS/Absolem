# absolem

[![CI](https://github.com/KamdynS/Absolem/actions/workflows/ci.yml/badge.svg)](https://github.com/KamdynS/Absolem/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

> See the *shape* of a change before reading any code.

`absolem` is a precursor to code review: it surfaces the structural API
that moved — types, interfaces, functions, methods, fields, variants,
consts — between two git refs, so you walk into a diff already holding a
mental model of what changed. Bodies are not the point; the contracts
are. The name nods to Alice's caterpillar.

![absolem's TUI on a small Rust change: an enum variant added, a new newtype, and a trait method whose signature changed](docs/assets/tui.png)

## Install

```sh
brew install KamdynS/tap/absolem
```

Or with a toolchain:

```sh
cargo install --locked --git https://github.com/KamdynS/Absolem
```

One binary; grammars are vendored in. Needs Rust 1.88 or newer. Once
absolem is published to crates.io, `cargo install absolem` will do the
same. The release also carries prebuilt binaries for macOS and Linux,
along with an installer script.

From a clone: `cargo install --locked --path .`

## Quickstart

```sh
cd your-go-or-rust-repo
git switch your-branch
absolem
```

That reviews your branch against the branch `origin/HEAD` points at.
`j`/`k` to move, `Tab` on a row to see the types it uses, `q` to quit.
Piped, it prints plain text instead — the same review on a small Rust
change looks like this:

```text
$ absolem | cat
src/event.rs
    pub enum Event {
        Added(String),
        Sold(String),
      + Restocked { sku: String, quantity: u32 },
      - Imported(String),
    }

src/money.rs
  + pub struct Money(pub u32);

src/store.rs
    pub struct Item {
        pub name: String,
      ~ pub price: Money,
          was: pub price: u32,
    }

    pub struct MemoryStore {
        items: HashMap<String, Item>,
    }

    impl Store for MemoryStore {
      ~ fn get(&self, name: &str) -> Option<&Item> {
          was: fn get(&self, name: &str) -> Option<Item> {
            …
        }
        fn put(&mut self, item: Item) -> Result<(), String> {
            …
        }
    }

    pub trait Store {
      ~ fn get(&self, name: &str) -> Option<&Item>;
          was: fn get(&self, name: &str) -> Option<Item>;
        fn put(&mut self, item: Item) -> Result<(), String>;
    }

  ~ pub fn cheapest<'a, I>(items: I) -> Option<&'a Item>
  ~ where
      ~ I: IntoIterator<Item = &'a Item>
  ~ {
      was: pub fn cheapest(items: &[Item]) -> Option<&Item> {
        …
    }
```

## Usage

```sh
absolem                    # review origin/HEAD's branch...HEAD in the TUI
absolem main..v2.0         # any range; .. and ... keep git semantics
absolem release            # bare base, head defaults to HEAD
absolem --worktree         # your uncommitted work, untracked files included
absolem HEAD.. -w          # just the uncommitted delta
absolem --pr 42            # fetch and review a PR/MR from origin by number
absolem --pr 42 origin/release/x  # ...against an explicit base
absolem --plain            # plain text (also the default when piped)
absolem --json             # schema-versioned JSON for machine consumers
absolem --markdown         # forge-flavored markdown for a CI comment
absolem --no-tests         # leave test code out of the review
```

A bare base and `...` compare against the merge base — what GitHub and
GitLab show on a PR. `..` diffs the two trees directly. Runs from any
directory inside the repo; the default base is the branch `origin/HEAD`
points at, and without a remote it falls back to your local
`main`/`master`. Refs are checked before git ever sees them: a typo (or
anything that looks like a flag) gets a plain "not a commit" error, and
a shallow clone gets told how to fetch the history it's missing.

Output marks each item `+` added, `-` removed, `~` modified (with the
old declaration beneath). Every line printed is the file's own text at
that ref: a composite carries the braces the source writes, a method
sits under the `impl` it belongs to, and an elided body is a `…` row
where the source has one. Nothing is reformatted or invented, so the listing
reads as the code it came from rather than a second notation — and it
is a listing, not a unit that compiles. A changed composite renders
**whole** — every field, variant, or method listed, unchanged members
as dimmed context, the changes in place. A deleted file lists
everything it took with it. Files whose API shape did not move are
omitted; a body-only change reports exactly that: no structural
changes. When no Go or Rust file
changed at all, absolem says so rather than vouching for a surface it
never looked at.

`--json` is documented field by field, with its compatibility promise,
in [`docs/JSON.md`](docs/JSON.md).

`--no-tests` leaves test code out of the listing: Go `_test.go` files and
`Test…`, `Benchmark…`, `Fuzz…`, and `Example…` functions, Rust files under
a `tests/` directory and items in a `#[cfg(test)]` module or carrying
`#[test]`, `#[tokio::test]`, or `#[rstest]`. A file that is test code
entirely disappears rather than hanging in the review as an empty block,
and when every changed file was test-only the review says so instead of
claiming the surface is untouched. Without the flag nothing changes: the
tests are part of the surface, as they always were.

### The TUI

Vim-style: `j`/`k` move (counts work: `5j`), `{`/`}` hop files,
`Ctrl-d`/`Ctrl-u` scroll, `gg`/`G` ends, `H`/`M`/`L` and `zt`/`zz`/`zb`
position, `/` search with `n`/`N`, `q` quits. Colors are ANSI palette
entries, so the view takes on your terminal's theme; modified rows mark
exactly the tokens that changed.

`Tab` expands the types the current row references — one level per
press: first the definition header, another `Tab` on it for its
members, and so on down (cycles are guarded). `gd` unfolds them and
lands on the first definition. When `gopls` is on your PATH and the
tree is a Go module, those edges are resolved through it: a definition
row names the type the server picked, even in another package, and a
definition outside the reviewed tree — the standard library, a
dependency — gets a `↗` row carrying its file and line. `Enter` opens
any of them. Without resolution (`gopls` missing, no `go.mod`, Rust)
the rows come from the name index and say `(by name)`, and a contested
name says how many definitions it matched.

`gr` inverts the same edges: every item whose declaration resolves to
the current type unfolds as a jumpable list, so a name that exists in
three packages stops dragging in the other two. A reference the server
could not place still shows up — matched by name — and its row says
`(by name)`, so a guess never reads as a resolved edge. The review
paints at once; the tree at head is parsed and resolved in the
background, and a `Tab`, `gd` or `gr` pressed before it's ready simply
waits for it.

`Enter` opens the item at its line in `$VISUAL`/`$EDITOR` (strictly
those; if neither is set, absolem tells you rather than guessing an
editor). Arguments are fine: `EDITOR="code -w"` works.

## In CI

`--markdown` writes a ready-to-post forge comment — a hidden marker to
update in place, `<details>` folding, and truncation under GitHub's
65,536-character limit. Copy-paste recipes for GitHub Actions and
GitLab, with a full sample comment, live in [`docs/CI.md`](docs/CI.md).

## Languages

Go and Rust, at the **syntactic tier** for shape: in-process tree-sitter
grammars, no resolution, deterministic against two refs. Extraction is
member-level — a struct field, enum variant, or interface method change
diffs to exactly that member. A changed file that fails to parse is
reported as unparseable, not as an untouched surface.

`--json` goes one step further for Go: when `gopls` is on your PATH, each
type reference a changed item mentions is resolved to the definition it
points to, over a scratch checkout of each ref, and the document reports
the tier it actually reached — `semantic` only when every edge resolved.
The TUI resolves the same way, for navigation rather than reporting.
Without `gopls` the output is what it always was. Resolution for Rust
(rust-analyzer) is direction, not yet code; see
[`docs/DESIGN.md`](docs/DESIGN.md).

## Limitations

- **Resolution is Go-only, and needs a module.** `Tab`, `gd` and `gr`
  resolve Go references through `gopls`; everywhere else they match by
  name and mark the row `(by name)`. A tree without a `go.mod`, a module
  whose dependencies were never downloaded, or a repo too large to check
  out falls back to the name index the same way. Rust stays displayed.
- **Go and Rust only.** Other changed files are counted as skipped, not
  analyzed.
- **Shallow clones** have no merge base to diff against. Fetch full
  history (`git fetch --unshallow`, `fetch-depth: 0`), or compare the
  tips directly with `..`.
- **Not everything is extracted.** Rust unions are skipped. A change to
  one doesn't show up.
- **`Enter` opens your working tree**, at the line the item has at the
  head being reviewed. Reviewing `--pr` or a ref range from a checkout
  that isn't that head, the line can be off.

## Architecture

```
producer.extract(ref) ─► Surface ┐
                                  ├─► core.diff() ─► ChangeSet ─► frontend
producer.extract(ref) ─► Surface ┘
```

Producers turn a ref into a `Surface`; the core diffs Surfaces into a
`ChangeSet`; frontends (TUI, plain text, JSON, markdown) display it.
Deeper reading: [`docs/DESIGN.md`](docs/DESIGN.md),
[`docs/EXAMPLES.md`](docs/EXAMPLES.md), [`docs/JSON.md`](docs/JSON.md),
[`docs/CI.md`](docs/CI.md),
[`docs/STYLE.md`](docs/STYLE.md), [`docs/AGENTS.md`](docs/AGENTS.md),
[`docs/RELEASING.md`](docs/RELEASING.md).
