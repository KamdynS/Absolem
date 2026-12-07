# JSON output (schema v3)

`absolem --json` writes one JSON document for the review, followed by a
newline. It is for machine consumers such as editor plugins and CI
scripts. Object key order is not significant.

## Document

| Field         | Type            | Meaning |
|---------------|-----------------|---------|
| `version`     | integer         | Schema version, currently `3`. See [Compatibility](#compatibility). |
| `absolem`     | string          | Version of the absolem binary that produced the document. |
| `tier`        | string          | Fidelity of the extraction. `"syntactic"`: tree-sitter only, so `refs` are displayed names, not resolved definitions. |
| `range`       | object          | What was compared; see below. |
| `analyzed`    | integer         | Changed files whose two sides a producer parsed and diffed (Go and Rust today). |
| `skipped`     | integer         | Changed files no producer supports. |
| `unparseable` | array of string | Changed files a producer could not parse, by path. Their surface is unknown, so they are absent from `files`. |
| `files`       | array of File   | Files whose API surface changed, in diff order. |

`analyzed`, `skipped`, and `unparseable` partition the changed files.
They tell an empty `files` apart: `analyzed: 0` with an empty
`unparseable` means nothing could be analyzed; `analyzed > 0` means the
surface is untouched. An unparseable file is neither — its surface is
unknown.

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
| `refs`      | array of string | Type names the declaration mentions. |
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
  "absolem": "0.1.0",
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

`absolem main..docs --json`, where only a text file changed:

```json
{"version":3,"absolem":"0.1.0","tier":"syntactic","range":{"base":"main","head":"docs","mode":".."},"analyzed":0,"skipped":1,"unparseable":[],"files":[]}
```

`absolem main --json`, where a deliberately broken `broken.go` was
added and nothing else changed:

```json
{"version":3,"absolem":"0.1.0","tier":"syntactic","range":{"base":"main","head":"HEAD","mode":"..."},"analyzed":0,"skipped":0,"unparseable":["broken.go"],"files":[]}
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
ignore unknown fields and tolerate unknown `kind` and `tier` values.
