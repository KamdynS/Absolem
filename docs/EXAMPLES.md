# Worked examples

Four reviews of changes that landed in this repository, one per pull
request. Every block of output below is absolem's own, over that PR's
own range, printed with the range so it can be re-run: both ends are
commits on `main` — the PR's merge commit carries them as its first and
second parent — so any clone with `main` has them. The gutter is the
one the README describes: `+` added, `-` removed, `~` modified with the
old declaration beneath it.

The output comes from the binary at the commit that added this page,
not the binary that ran when the PR was open, so fidelity that landed
since shows through: a deleted file lists the items it took with it,
declarations sit nested inside their module, and every line is the
source's own text. Where a review is long, the listing is cut and says
how much was cut.

## New types, and the signature that has to carry them

[#16](https://github.com/KamdynS/Absolem/pull/16) — *Carry review
metadata in JSON schema v3 and document it*. The JSON document learned
to name its own tier, coverage, and range.

```sh
$ absolem 43f1b10...f87fa36
```

```text
src/core.rs
  + pub(crate) enum Tier {
      + Syntactic,
  + }

  + impl Tier {
      + pub(crate) const fn as_str(self) -> &'static str {
            …
      + }
  + }

src/json.rs
  + pub(crate) struct ReviewMeta<'a> {
      + pub(crate) absolem: &'a str,
      + pub(crate) range: &'a RefRange,
      + pub(crate) tier: Tier,
      + pub(crate) coverage: Coverage,
  + }

  ~ pub(crate) fn render_json(
      ~ out: &mut impl Write,
      ~ review: &[FileChange],
      ~ meta: &ReviewMeta<'_>,
  ~ ) -> io::Result<()> {
      was: pub(crate) fn render_json(
              out: &mut impl Write,
              review: &[FileChange],
              coverage: Coverage,
          ) -> io::Result<()> {
        …
    }

  + fn range_json(range: &RefRange) -> Value {
        …
  + }

    mod tests {
        fn item(name: &str, kind: Kind, sig: &str, line: u32) -> Item {
            …
        }
      + fn range(head: Rev, mode: DiffMode) -> RefRange {
            …
      + }
      + fn render_with(review: &[FileChange], range: &RefRange, coverage: Coverage) -> Value {
            …
      + }
        fn render(review: &[FileChange]) -> Value {
            …
        }
      + fn document(analyzed: usize, files: &Value) -> Value {
            …
      + }
      + fn empty_review_carries_the_v3_envelope() {
            …
      + }
      + fn coverage_tells_nothing_analyzed_from_untouched() {
            …
      + }
      + fn range_names_both_sides_and_the_mode() {
            …
      + }
      + fn working_tree_head_is_null() {
            …
      + }
        fn output_ends_with_a_newline() {
            …
        }
        fn blocks_nest_members_with_statuses_and_refs() {
            …
        }
        fn deleted_file_has_deleted_status_and_removed_items() {
            …
        }
      - fn render_covering(review: &[FileChange], coverage: Coverage) -> Value {
            …
      - }
      - fn empty_review_is_versioned_with_no_files() {
            …
      - }
      - fn skipped_files_are_counted() {
            …
      - }
    }

tests/git_edge.rs
  + fn json_output_is_schema_v3_with_review_metadata() {
        …
  + }

  - fn json_output_is_schema_v2_with_member_grouping() {
        …
  - }
```

The patch is 275 added lines over five files, and the whole of it
hangs off a parameter: `render_json` stops taking `Coverage` and starts
taking a `ReviewMeta` that wraps it with the range and the tier. The
review says that in three blocks — a new enum, a new struct, then the
old signature beneath the new one — so the change reads as one envelope
and one signature instead of the volume of edits that fell out of it.
The test modules are here too: every helper and test that arrived or
left, listed as a signature, none of it requiring a body to be read.

The same review as the PR comment, `absolem 43f1b10...f87fa36 --markdown`,
cut where the second file starts to fold:

````markdown
<!-- absolem -->
### absolem — shape of the change

`43f1b10...f87fa36` · 3 files · +17 ~1 -4

**`src/core.rs`**

```diff
+   pub(crate) enum Tier {
+       Syntactic,
+   }

+   impl Tier {
+       pub(crate) const fn as_str(self) -> &'static str {
            …
+       }
+   }
```

<details>
<summary><b><code>src/json.rs</code></b> · 71 lines</summary>
````

The other 88 lines are `src/json.rs` and `tests/git_edge.rs` under
`<details>`. That marker and the fold are what let a CI job find its own
comment and update it in place; [`CI.md`](./CI.md) has the rest of the
contract.

## The type that leaves takes its members

[#2](https://github.com/KamdynS/Absolem/pull/2) — *Diff two Surfaces
into a ChangeSet of added/removed/modified items*. The walking skeleton
had one declaration type; this change gave items an identity and deleted
`src/decl.rs` behind it.

```sh
$ absolem 828e78c...abcd31a
```

```text
src/core.rs
  + pub(crate) enum Change {
      + Added(Item),
      + Removed(Item),
      + Modified { before: Item, after: Item },
  + }

  + pub(crate) struct ChangeSet {
      + pub(crate) changes: Vec<Change>,
  + }

  + impl ChangeSet {
      + pub(crate) const fn is_empty(&self) -> bool {
            …
      + }
  + }

  + pub(crate) fn diff(base: &Surface, head: &Surface) -> ChangeSet {
        …
  + }
```

The 37 lines cut here are the new test module's listing; the file the
change deleted comes next, and the types that replaced it:

```text
DELETED src/decl.rs
  - pub(crate) struct Decl {
      - pub(crate) signature: String,
      - pub(crate) kind: Kind,
  - }

  - pub(crate) enum Kind {
      - Function,
      - Method,
      - Struct,
      - Interface,
      - TypeAlias,
      - Const,
      - Var,
  - }

src/item.rs
  + pub(crate) struct Item {
      + pub(crate) id: ItemId,
      + pub(crate) signature: String,
  + }

  + pub(crate) struct ItemId {
      + pub(crate) path: PathBuf,
      + pub(crate) kind: Kind,
      + pub(crate) name: String,
  + }

  + pub(crate) enum Kind {
      + Function,
      + Method,
      + Struct,
      + Interface,
      + Type,
      + TypeAlias,
      + Const,
      + Var,
  + }
```

A bare `DELETED src/decl.rs` is the honest minimum, and it is what this
binary printed when the PR was open. Listing what went with it is the
difference between knowing a file is gone and knowing a struct's two
fields and an enum's seven variants went with it, and it puts the answer
to "what replaced `Decl`?" on the same screen as the question. The other
260 lines are the rest of the diff engine — `src/main.rs`,
`src/producer/go.rs`, `src/render.rs`, `src/surface.rs`.

## A trait takes the place of one concrete producer

[#4](https://github.com/KamdynS/Absolem/pull/4) — *Add a Rust producer
alongside Go behind a producer registry*. One producer was no longer
enough to name, so the code that walked a changed file had to speak to
whichever one the path dispatched to.

```sh
$ absolem 614a787...7095ff9
```

```text
src/item.rs
    pub(crate) enum Kind {
        Function,
        Method,
        Struct,
        Interface,
        Type,
        TypeAlias,
        Const,
        Var,
      + Enum,
      + Trait,
      + Static,
    }

src/main.rs
  ~ fn build_review(
      ~ git: &impl GitRepo,
      ~ registry: &mut Registry,
      ~ base: &str,
      ~ files: &[ChangedFile],
  ~ ) -> Result<Vec<FileChange>> {
      was: fn build_review(
              git: &impl GitRepo,
              producer: &mut GoProducer,
              base: &str,
              files: &[ChangedFile],
          ) -> Result<Vec<FileChange>> {
        …
    }

  ~ fn surface_at(
      ~ git: &impl GitRepo,
      ~ producer: &mut dyn Producer,
      ~ rev: &str,
      ~ path: &Path,
  ~ ) -> Result<Surface> {
      was: fn surface_at(
              git: &impl GitRepo,
              producer: &mut GoProducer,
              rev: &str,
              path: &Path,
          ) -> Result<Surface> {
        …
    }

src/producer.rs
  + pub(crate) enum ProducerError {
      + LanguageLoad(#[from] tree_sitter::LanguageError),
      + NoTree,
  + }

  + pub(crate) trait Producer {
      + fn extract(&mut self, path: &Path, source: &str) -> Result<Surface, ProducerError>;
  + }

  + pub(crate) struct Registry {
      + by_extension: HashMap<&'static str, Box<dyn Producer>>,
  + }

  + impl Registry {
      + pub(crate) fn with_defaults() -> Result<Self, ProducerError> {
            …
      + }
      + pub(crate) fn supports(&self, path: &Path) -> bool {
            …
      + }
      + pub(crate) fn for_path(&mut self, path: &Path) -> Option<&mut (dyn Producer + 'static)> {
            …
      + }
  + }

  + fn extension(path: &Path) -> Option<&str> {
        …
  + }

  + mod tests {
      + fn dispatches_by_extension() {
            …
      + }
      + fn each_producer_extracts_its_own_language() {
            …
      + }
  + }

src/producer/go.rs
    pub(crate) struct GoProducer {
        parser: Parser,
    }

    impl GoProducer {
      ~ pub(crate) fn new() -> Result<Self, ProducerError> {
          was: pub(crate) fn new() -> Result<Self, GoError> {
            …
        }
    }

  + impl Producer for GoProducer {
      + fn extract(&mut self, path: &Path, source: &str) -> Result<Surface, ProducerError> {
            …
      + }
  + }

  - impl GoProducer {
      - pub(crate) fn extract(&mut self, path: &Path, source: &str) -> Result<Surface, GoError> {
            …
      - }
  - }

  - pub(crate) enum GoError {
      - LanguageLoad(#[from] tree_sitter::LanguageError),
      - NoTree,
  - }
```

The line to hunt for in the diff is `producer: &mut dyn Producer` in
`surface_at`'s signature. Here it sits one block below `build_review`'s
change, with the trait it names three sections below, and with `impl
Producer for GoProducer` arriving exactly where `impl GoProducer`'s
`extract` sat — one method, a new owner. `Kind` growing `Enum`, `Trait`,
and `Static` is the other half of the shift: three kinds that exist for
the Rust producer arriving in the elided part. The remaining 119 lines
are `src/producer/rust.rs`, that second implementor.

## One parameter through the extraction walk

[#33](https://github.com/KamdynS/Absolem/pull/33) — *Show the items an
inline `mod` holds*. Items declared inside a module needed an identity,
and every function that walks the tree needed to know where it was
standing.

```sh
$ absolem 592a583...cfc206a
```

```text
src/item.rs
    pub(crate) enum Kind {
        Function,
        Method,
        Struct,
        Interface,
        Type,
        TypeAlias,
        Const,
        Var,
        Enum,
        Trait,
        Static,
      + Module,
        Field,
        InterfaceMethod,
        Variant,
        TraitMethod,
        AssocType,
    }

    impl Kind {
        pub(crate) const fn as_str(self) -> &'static str {
            …
        }
    }
```

The 86 lines before that are a helper in `src/core.rs` for finding a
block by name, and its tests. In the walker itself:

```text
src/producer/rust.rs
  + struct Scope {
      + prefix: String,
      + parent: Option<String>,
      + placement: Placement,
  + }

  + impl Scope {
      + const fn top() -> Self {
            …
      + }
      + fn module(&self, name: &str) -> Self {
            …
      + }
      + fn qualify(&self, name: &str) -> String {
            …
      + }
  + }

  ~ fn extract_into(node: Node<'_>, source: &str, path: &Path, scope: &Scope, out: &mut Surface) {
      was: fn extract_into(node: Node<'_>, source: &str, path: &Path, out: &mut Surface) {
        …
    }

  + fn extract_module(node: Node<'_>, source: &str, path: &Path, scope: &Scope, out: &mut Surface) {
        …
  + }

  ~ fn extract_struct_fields(
      ~ node: Node<'_>,
      ~ source: &str,
      ~ path: &Path,
      ~ scope: &Scope,
      ~ out: &mut Surface,
  ~ ) {
      was: fn extract_struct_fields(node: Node<'_>, source: &str, path: &Path, out: &mut Surface) {
        …
    }

  ~ fn extract_variants(node: Node<'_>, source: &str, path: &Path, scope: &Scope, out: &mut Surface) {
      was: fn extract_variants(node: Node<'_>, source: &str, path: &Path, out: &mut Surface) {
        …
    }

  ~ fn extract_trait_members(
      ~ node: Node<'_>,
      ~ source: &str,
      ~ path: &Path,
      ~ scope: &Scope,
      ~ out: &mut Surface,
  ~ ) {
      was: fn extract_trait_members(node: Node<'_>, source: &str, path: &Path, out: &mut Surface) {
        …
    }

  ~ fn push_named(
      ~ node: Node<'_>,
      ~ source: &str,
      ~ path: &Path,
      ~ scope: &Scope,
      ~ kind: Kind,
      ~ shape_cut: Option<usize>,
      ~ out: &mut Surface,
  ~ ) {
      was: fn push_named(
              node: Node<'_>,
              source: &str,
              path: &Path,
              kind: Kind,
              shape_cut: Option<usize>,
              out: &mut Surface,
          ) {
        …
    }

  ~ fn extract_impl(node: Node<'_>, source: &str, path: &Path, scope: &Scope, out: &mut Surface) {
      was: fn extract_impl(node: Node<'_>, source: &str, path: &Path, out: &mut Surface) {
        …
    }
```

Six signatures gain `scope: &Scope`, and each one prints the signature
it replaced. In the diff those are six one-line edits scattered through
a 511-line patch, each buried in the body changes they forced; here they
stack, and the shape is one parameter threaded through one walk, with a
`Module` kind for what the new scope produces. The other 288 lines are
the walker's module case and tests, `src/layout.rs`, and `src/render.rs`
gaining its `Tally`.

## The semantic tier

No example here, and the reason is this repository rather than the
binary: absolem is written in Rust, `main` has never carried a `.go`
file, and the resolution that gopls does only runs over Go. The slice
that landed ([#34](https://github.com/KamdynS/Absolem/pull/34)) reviews
as its own machinery — `Tier::Semantic`, `Resolution`, `Resolver` and its
`Gopls` implementor — which is a fair look at the code and no look at
the feature. For the feature, run `--json` over a Go change with `gopls`
on `PATH`; the document's `resolution` fields are in
[`JSON.md`](./JSON.md).
