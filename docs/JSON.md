# JSON output (schema v3)

`absolem --json` writes one JSON document for the review, followed by a
newline. It is for machine consumers such as editor plugins and CI
scripts. Object key order is not significant.

## Document

| Field         | Type            | Meaning |
|---------------|-----------------|---------|
| `version`     | integer         | Schema version, currently `3`. See [Compatibility](#compatibility). |
| `absolem`     | string          | Version of the absolem binary that produced the document. |
| `tier`        | string          | Fidelity of the extraction. `"syntactic"`: tree-sitter only, so `refs` are displayed names, not resolved definitions. `"semantic"`: every reference edge in the review resolved to a definition. |
| `range`       | object          | What was compared; see below. |
| `analyzed`    | integer         | Changed files whose two sides a producer parsed and diffed (Go and Rust today). |
| `skipped`     | integer         | Changed files no producer supports. |
| `unparseable` | array of string | Changed files a producer could not parse, by path. Their surface is unknown, so they are absent from `files`. |
| `files`       | array of File   | Files whose API surface changed, in diff order. |
| `tests_excluded` | integer      | Optional. Changed files whose only structural change was test code, left out by `--no-tests`. Absent without the flag, so a run that shows tests writes what it wrote before this existed. |
| `resolution`  | object          | Optional. What resolution achieved; see below. Absent when no language server was found, and on reviews with no reference edges or no Go in the change. |

`analyzed`, `skipped`, and `unparseable` partition the changed files.
They tell an empty `files` apart: `analyzed: 0` with an empty
`unparseable` means nothing could be analyzed; `analyzed > 0` means the
surface is untouched. An unparseable file is neither — its surface is
unknown. A test-only file is counted in `analyzed` and also in
`tests_excluded`, so a review left empty entirely by `--no-tests` reads
as `analyzed == tests_excluded` rather than as an untouched surface.

### `resolution`

Present when a language server was found — and then it says what
happened whether resolution succeeded or not. Absent when no server was on
the PATH, and when the review had no reference edge to resolve; `tier`
alone then says what the fidelity was, and the document is byte-for-byte
what a release without a semantic tier wrote.

| Field      | Type    | Meaning |
|------------|---------|---------|
| `refs`     | integer | Reference edges the review carries, both sides and members included. |
| `resolved` | integer | How many of them carry a definition. |
| `reason`   | string  | Only when `tier` is `"syntactic"`: why. A stable word — `"incomplete"` (some edges have no definition, including every non-Go edge), `"no-module"`, `"tree-too-large"`, `"server-failed"`, `"timed-out"`. |

`resolution` never overstates: a review is `"semantic"` only when
`resolved == refs` and the run reported no failure, so a partial pass
names the weaker tier and the counts say how far it got.

### `range`

| Field  | Type           | Meaning |
|--------|----------------|---------|
| `base` | string         | Base ref as given (or defaulted), e.g. `"origin/main"`. |
| `head` | string \| null | Head ref, e.g. `"HEAD"`; `null` when the head is the working tree (`--worktree`). |
| `mode` | string         | `"..."`: changes since the merge base (the default, what a PR shows). `".."`: a direct diff between the two sides. |

### File

| Field    | Type          | Meaning |
|----------|---------------|---------|
| `path`   | string        | Repo-root-relative path. |
| `status` | string        | `"changed"` or `"deleted"`. |
| `items`  | array of Item | Top-level items, with their members nested. A deleted file lists its removed items. |

### Item

| Field       | Type           | Meaning |
|-------------|----------------|---------|
| `status`    | string         | `"added"`, `"removed"`, `"modified"`, or `"unchanged"` (context: a composite whose members changed carries all of them). |
| `kind`      | string         | `function`, `method`, `struct`, `interface`, `type`, `type_alias`, `const`, `var`, `enum`, `trait`, `static`, `field`, `interface_method`, `variant`, `trait_method`, `assoc_type`, `module`. |
| `name`      | string         | Name; members are qualified, e.g. `"Client.retries"` or `"inner::Thing"`. |
| `signature` | string         | The declaration as written at that ref, verbatim: whole source lines, the first line's indentation removed, and any body or initializer on later lines elided. May span lines. |
| `line`      | integer        | 1-based line: head side, or base side for a removed item. |
| `refs`      | array of string | Type names the declaration mentions, as written. |
| `resolved`  | array of object | Optional. Where those names point, one entry per resolved edge: `name` (as it appears in `refs`), `path`, and `line`. `path` is repo-relative inside the repository and absolute outside it — the standard library, a dependency. Absent when nothing resolved. |
| `members`   | array of Item  | Fields, variants, interface/trait methods, and the items declared inside a `module`; nesting follows the source, and a `removed` composite carries its members as `removed`. |
| `before`    | object         | Only on `modified`: the base side's `signature` and `line`. |

`signature` is the file's own text, not a rendered or normalized form:
braces the source writes are part of it, a Go method keeps the receiver
it was declared with, and a body that starts on a later line is simply
absent. Earlier releases (through 0.1.0) carried a synthesized
single-line signature such as `Client.retries int`; the field's type
and position are unchanged, so the schema version stays at 3. Consumers
that key on `kind` and `name` — the stable identity — are unaffected.

## Examples

`absolem main --json`, where `feature` adds a field and a parameter in
`client.go`, deletes `old.rs`, and edits `notes.txt`:

```json
{
  "version": 3,
  "absolem": "0.2.0",
  "tier": "syntactic",
  "range": { "base": "main", "head": "HEAD", "mode": "..." },
  "analyzed": 2,
  "skipped": 1,
  "unparseable": [],
  "files": [
    {
      "path": "client.go",
      "status": "changed",
      "items": [
        {
          "status": "unchanged",
          "kind": "struct",
          "name": "Client",
          "signature": "type Client struct {",
          "line": 3,
          "refs": [],
          "members": [
            { "status": "unchanged", "kind": "field", "name": "Client.timeout", "signature": "timeout int", "line": 4, "refs": [], "members": [] },
            { "status": "added", "kind": "field", "name": "Client.retries", "signature": "retries int", "line": 5, "refs": [], "members": [] }
          ]
        },
        {
          "status": "modified",
          "kind": "function",
          "name": "Dial",
          "signature": "func Dial(addr string, retries int) *Client {",
          "line": 8,
          "refs": ["Client"],
          "members": [],
          "before": { "signature": "func Dial(addr string) *Client {", "line": 7 }
        }
      ]
    },
    {
      "path": "old.rs",
      "status": "deleted",
      "items": [
        { "status": "removed", "kind": "function", "name": "legacy", "signature": "pub fn legacy() -> u8 {", "line": 1, "refs": [], "members": [] }
      ]
    }
  ]
}
```

`absolem main --json` with `gopls` installed, reviewing a Go module where
`Connect` gains a parameter whose type lives in the standard library:

```json
{
  "version": 3,
  "absolem": "0.2.0",
  "tier": "semantic",
  "range": { "base": "main", "head": "HEAD", "mode": "..." },
  "analyzed": 1,
  "skipped": 0,
  "unparseable": [],
  "resolution": { "refs": 5, "resolved": 5 },
  "files": [{
    "path": "main.go",
    "status": "changed",
    "items": [{
      "status": "modified",
      "kind": "function",
      "name": "Connect",
      "signature": "func Connect(cfg Config, r io.Reader) (*store.Client, error) {",
      "line": 13,
      "refs": ["Config", "io.Reader", "store.Client"],
      "resolved": [
        { "name": "Config", "path": "main.go", "line": 9 },
        { "name": "io.Reader", "path": "/usr/local/go/src/io/io.go", "line": 86 },
        { "name": "store.Client", "path": "store/store.go", "line": 3 }
      ],
      "members": [],
      "before": { "signature": "func Connect(cfg Config) (*store.Client, error) {", "line": 9 }
    }]
  }]
}
```

Where `gopls` is missing, the same review carries no `resolution`, no
`resolved`, and `"tier": "syntactic"` — the document an earlier release
wrote.

`absolem main..docs --json`, where only a text file changed:

```json
{"version":3,"absolem":"0.2.0","tier":"syntactic","range":{"base":"main","head":"docs","mode":".."},"analyzed":0,"skipped":1,"unparseable":[],"files":[]}
```

`absolem main --json`, where a deliberately broken `broken.go` was
added and nothing else changed:

```json
{"version":3,"absolem":"0.2.0","tier":"syntactic","range":{"base":"main","head":"HEAD","mode":"..."},"analyzed":0,"skipped":0,"unparseable":["broken.go"],"files":[]}
```

`absolem main --json --no-tests`, where the change added `client_test.go`
and touched nothing else:

```json
{"version":3,"absolem":"0.1.0","tier":"syntactic","range":{"base":"main","head":"HEAD","mode":"..."},"analyzed":1,"skipped":0,"unparseable":[],"tests_excluded":1,"files":[]}
```

## Compatibility

`version` changes only on a breaking change. Within a version, consumers
can rely on every documented field keeping its name, type, and meaning.

**Bumps the version:** removing or renaming a field; changing a field's
type or meaning (for example, making `refs` resolved definitions instead
of names); changing or removing a `status` or `mode` value, or adding a
new one.

**Additive, no bump:** new fields on any object; new `kind` values (as
languages and producers land); new `tier` values. Consumers should
ignore unknown fields and tolerate unknown `kind` and `tier` values. The
`resolution` object, the per-item `resolved` array, and `tests_excluded`
arrived this way: `refs` keeps its type and meaning, and a document
written without them is what earlier releases wrote.
