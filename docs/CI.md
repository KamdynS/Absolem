# absolem in CI

The same review, posted by a pipeline instead of a terminal. `--markdown`
writes the comment; the recipes below post it and keep it current.

The comment opens with a hidden `<!-- absolem -->` marker, so a job can find and
update its own comment instead of piling up new ones; long files fold
under `<details>`, and files that would push the comment past GitHub's
65,536-character limit are dropped with a note. A three-file Go change
renders as:

````markdown
<!-- absolem -->
### absolem — shape of the change

`origin/main...HEAD` · 3 files · +5 ~1 -3

**`store/legacy.go`** — deleted

```diff
-   func LegacyImport(path string) ([]Item, error) { return nil, nil }
-   const LegacyFormat = "csv-v1"
```

**`store/mem.go`**

```diff
    type memStore struct{ items map[string]Item }

    func (m *memStore) Get(ctx context.Context, sku string) (Item, error) {
        …
    }
    func (m *memStore) Put(ctx context.Context, item Item) error {
        …
    }
+   func (m *memStore) Reserve(ctx context.Context, sku string, qty int) error {
        …
+   }
```

**`store/store.go`**

```diff
    type Item struct {
        SKU        string
        Name       string
+       PriceCents int64
+       Stock      int
-       Price int
    }

    type Store interface {
        Get(ctx context.Context, sku string) (Item, error)
        Put(ctx context.Context, item Item) error
+       Reserve(ctx context.Context, sku string, qty int) error
    }

-   func New() Store { return &memStore{items: map[string]Item{}} }
+   func New(opts ...Option) Store { return &memStore{items: map[string]Item{}} }
+   type Option func(*memStore)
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
