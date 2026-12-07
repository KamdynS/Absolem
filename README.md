# absolem

[![CI](https://github.com/KamdynS/Absolem/actions/workflows/ci.yml/badge.svg)](https://github.com/KamdynS/Absolem/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

> See the *shape* of a change before reading any code.

`absolem` is a precursor to code review: it surfaces the structural API
that moved — types, interfaces, functions, methods, fields, variants,
consts — between two git refs, so you walk into a diff already holding a
mental model of what changed. Bodies are not the point; the contracts
are. The name nods to Alice's caterpillar.

![absolem's TUI on a small Go change: a deleted file, new fields and methods, and a modified constructor with its referenced types expanded](docs/assets/tui.png)

## Install

```sh
cargo install --locked --git https://github.com/KamdynS/Absolem
```

One binary; grammars are vendored in. Needs Rust 1.88 or newer. Once
absolem is published to crates.io, `cargo install absolem` will do the
same. Prebuilt binaries are coming with the first release.

From a clone: `cargo install --locked --path .`

## Quickstart

```sh
cd your-go-or-rust-repo
git switch your-branch
absolem
```

That reviews your branch against the branch `origin/HEAD` points at.
`j`/`k` to move, `Tab` on a row to see the types it uses, `q` to quit.
Piped, it prints plain text instead — the same review on a small Go
change looks like this:

```text
$ absolem | cat
DELETED store/legacy.go
  - func LegacyImport(path string) ([]Item, error)
  - const LegacyFormat = "csv-v1"

store/mem.go

    type memStore struct
        memStore.items map[string]Item
        func (m *memStore) Get(ctx context.Context, sku string) (Item, error)
        func (m *memStore) Put(ctx context.Context, item Item) error
      + func (m *memStore) Reserve(ctx context.Context, sku string, qty int) error

store/store.go

    type Item struct
        Item.SKU string
        Item.Name string
      + Item.PriceCents int64
      + Item.Stock int
      - Item.Price int

    type Store interface
        Store.Get(ctx context.Context, sku string) (Item, error)
        Store.Put(ctx context.Context, item Item) error
      + Store.Reserve(ctx context.Context, sku string, qty int) error

  ~ func New(opts ...Option) Store
      was: func New() Store
  + type Option func(*memStore)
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
```

A bare base and `...` compare against the merge base — what GitHub and
GitLab show on a PR. `..` diffs the two trees directly. Runs from any
directory inside the repo; the default base is the branch `origin/HEAD`
points at, and without a remote it falls back to your local
`main`/`master`. Refs are checked before git ever sees them: a typo (or
anything that looks like a flag) gets a plain "not a commit" error, and
a shallow clone gets told how to fetch the history it's missing.

Output marks each item `+` added, `-` removed, `~` modified (with the
old signature beneath). A changed composite renders **whole** — every
field, variant, or method listed, unchanged members as dimmed context,
the changes in place. A deleted file lists everything it took with it.
Files whose API shape did not move are omitted; a body-only change
reports exactly that: no structural changes. When no Go or Rust file
changed at all, absolem says so rather than vouching for a surface it
never looked at.

`--json` is documented field by field, with its compatibility promise,
in [`docs/JSON.md`](docs/JSON.md).

### The TUI

Vim-style: `j`/`k` move (counts work: `5j`), `{`/`}` hop files,
`Ctrl-d`/`Ctrl-u` scroll, `gg`/`G` ends, `H`/`M`/`L` and `zt`/`zz`/`zb`
position, `/` search with `n`/`N`, `q` quits. Colors are ANSI palette
entries, so the view takes on your terminal's theme; modified rows mark
exactly the tokens that changed.

`Tab` expands the types the current row references — one level per
press: first the definition header, another `Tab` on it for its
members, and so on down (cycles are guarded), resolved by name against
the whole tree at head. Unfolded rows are first-class: cursor onto
them, `Enter` to open one at its declaration. `gr` shows references —
every item whose signature mentions the current type unfolds as a
jumpable list. When a name has competing definitions the header says so
("1 of 3 definitions") rather than guessing silently. The review paints
at once; the tree at head is indexed in the background, and a `Tab` or
`gr` pressed before it's ready simply waits for it.

`Enter` opens the item at its line in `$VISUAL`/`$EDITOR` (strictly
those; if neither is set, absolem tells you rather than guessing an
editor). Arguments are fine: `EDITOR="code -w"` works.

## In CI

`--markdown` writes a ready-to-post comment. It opens with a hidden
`<!-- absolem -->` marker, so a job can find and update its own comment
instead of piling up new ones; long files fold under `<details>`, and
files that would push the comment past GitHub's 65,536-character limit
are dropped with a note. The change above renders as:

````markdown
<!-- absolem -->
### absolem — shape of the change

`origin/main...HEAD` · 3 files · +5 ~1 -3

**`store/legacy.go`** — deleted

```diff
- func LegacyImport(path string) ([]Item, error)
- const LegacyFormat = "csv-v1"
```

**`store/mem.go`**

```diff
  type memStore struct
    memStore.items map[string]Item
    func (m *memStore) Get(ctx context.Context, sku string) (Item, error)
    func (m *memStore) Put(ctx context.Context, item Item) error
+   func (m *memStore) Reserve(ctx context.Context, sku string, qty int) error
```

**`store/store.go`**

```diff
  type Item struct
    Item.SKU string
    Item.Name string
+   Item.PriceCents int64
+   Item.Stock int
-   Item.Price int

  type Store interface
    Store.Get(ctx context.Context, sku string) (Item, error)
    Store.Put(ctx context.Context, item Item) error
+   Store.Reserve(ctx context.Context, sku string, qty int) error

- func New() Store
+ func New(opts ...Option) Store
+ type Option func(*memStore)
```
````

Both recipes need full history — absolem diffs against the merge base,
which a depth-1 checkout doesn't have.

**GitHub Actions** (`.github/workflows/absolem.yml`):

```yaml
name: absolem
on: pull_request

permissions:
  contents: read
  pull-requests: write

jobs:
  shape:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 0
      - run: cargo install --locked --git https://github.com/KamdynS/Absolem
      - run: absolem --markdown "origin/$BASE" > absolem.md
        env:
          BASE: ${{ github.base_ref }}
      - name: Post or update the comment
        env:
          GH_TOKEN: ${{ github.token }}
          PR: ${{ github.event.pull_request.number }}
        run: |
          id=$(gh api "repos/$GITHUB_REPOSITORY/issues/$PR/comments" --paginate \
            --jq '.[] | select(.body | startswith("<!-- absolem -->")) | .id' | head -n1)
          if [ -n "$id" ]; then
            gh api -X PATCH "repos/$GITHUB_REPOSITORY/issues/comments/$id" -F body=@absolem.md
          else
            gh api "repos/$GITHUB_REPOSITORY/issues/$PR/comments" -F body=@absolem.md
          fi
```

PRs from forks get a read-only token, so the comment step fails there;
the review itself still runs.

**GitLab CI** (`.gitlab-ci.yml`). `ABSOLEM_TOKEN` is a project access
token with the `api` scope, stored as a masked CI/CD variable:

```yaml
absolem:
  image: rust:latest
  rules:
    - if: $CI_PIPELINE_SOURCE == "merge_request_event"
  variables:
    GIT_DEPTH: 0
  script:
    - apt-get update -qq && apt-get install -y -qq jq
    - cargo install --locked --git https://github.com/KamdynS/Absolem
    - TARGET="$CI_MERGE_REQUEST_TARGET_BRANCH_NAME"
    - git fetch origin "+refs/heads/$TARGET:refs/remotes/origin/$TARGET"
    - absolem --markdown "origin/$TARGET" > absolem.md
    - |
      notes="$CI_API_V4_URL/projects/$CI_PROJECT_ID/merge_requests/$CI_MERGE_REQUEST_IID/notes"
      id=$(curl -sf -H "PRIVATE-TOKEN: $ABSOLEM_TOKEN" "$notes?per_page=100" \
        | jq -r '[.[] | select(.body | startswith("<!-- absolem -->"))][0].id // empty')
      body=$(jq -Rs '{body: .}' absolem.md)
      if [ -n "$id" ]; then
        curl -sf -X PUT -H "PRIVATE-TOKEN: $ABSOLEM_TOKEN" -H "Content-Type: application/json" -d "$body" "$notes/$id"
      else
        curl -sf -X POST -H "PRIVATE-TOKEN: $ABSOLEM_TOKEN" -H "Content-Type: application/json" -d "$body" "$notes"
      fi
```

absolem informs; it never fails the build over what it finds.

## Languages

Go and Rust, at the **syntactic tier**: in-process tree-sitter grammars,
no resolution, deterministic against two refs. Extraction is
member-level — a struct field, enum variant, or interface method change
diffs to exactly that member. Semantic tiers (gopls, rust-analyzer)
are direction, not yet code; see [`docs/DESIGN.md`](docs/DESIGN.md).

## Limitations

- **Syntactic only.** Type references are names, not resolved
  definitions — `Tab` and `gr` match by name, which is why competing
  definitions are flagged rather than picked.
- **Go and Rust only.** Other changed files are counted as skipped, not
  analyzed.
- **Shallow clones** have no merge base to diff against. Fetch full
  history (`git fetch --unshallow`, `fetch-depth: 0`), or compare the
  tips directly with `..`.
- **Not everything is extracted.** Rust items inside inline `mod { … }`
  blocks, unions and macros (`macro_rules!`) are skipped, as are Go
  declarations tree-sitter can't parse. A change to them doesn't show
  up.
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
[`docs/JSON.md`](docs/JSON.md), [`docs/STYLE.md`](docs/STYLE.md),
[`docs/AGENTS.md`](docs/AGENTS.md).
