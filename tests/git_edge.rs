//! End-to-end tests of the git edge: the real binary against real
//! repositories. Everything pure is unit-tested against in-memory
//! fakes; these cover the one thing fakes cannot — that the
//! assumptions baked into the real capability implementations hold
//! against actual git. Deliberately few: coverage here mirrors where
//! boundary bugs have actually appeared.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_types,
    clippy::disallowed_methods
)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// A throwaway repository in the system temp directory, deleted on
/// drop. Git is pinned per-repo (branch name, identity, no signing)
/// and cut off from user/system config, so tests behave identically
/// on any contributor's machine and in CI.
struct ScratchRepo {
    dir: PathBuf,
}

impl ScratchRepo {
    fn new() -> Self {
        let unique = format!(
            "absolem-git-edge-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&dir).unwrap();
        let repo = Self { dir };
        repo.git(&["init", "-q", "-b", "main"]);
        repo.git(&["config", "user.name", "absolem-tests"]);
        repo.git(&["config", "user.email", "tests@absolem.invalid"]);
        repo.git(&["config", "commit.gpgsign", "false"]);
        repo
    }

    fn git(&self, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(&self.dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn write(&self, path: &str, content: &str) {
        let full = self.dir.join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(full, content).unwrap();
    }

    fn commit(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", message]);
    }

    /// Runs the built absolem binary in `subdir` of the repo, asserting
    /// success and returning stdout. The same config isolation applies:
    /// absolem shells out to git itself.
    fn absolem_in(&self, subdir: &str, args: &[&str]) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_absolem"))
            .args(args)
            .current_dir(self.dir.join(subdir))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "absolem {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn absolem(&self, args: &[&str]) -> String {
        self.absolem_in("", args)
    }

    /// Runs the built absolem binary at the repo root, asserting failure
    /// and returning stderr.
    fn absolem_fails(&self, args: &[&str]) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_absolem"))
            .args(args)
            .current_dir(&self.dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .unwrap();
        assert!(!out.status.success(), "absolem {args:?} succeeded");
        String::from_utf8(out.stderr).unwrap()
    }
}

impl Drop for ScratchRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A repo whose feature branch adds `B` to a Go file, while main moved
/// on and added `C` to the same file after the branch point — the
/// setup that distinguishes merge-base from tip-to-tip comparison.
fn diverged_repo() -> ScratchRepo {
    let repo = ScratchRepo::new();
    repo.write("f.go", "package p\n\nfunc A() {}\n");
    repo.commit("base");
    repo.git(&["checkout", "-q", "-b", "feature"]);
    repo.write("f.go", "package p\n\nfunc A() {}\n\nfunc B() {}\n");
    repo.commit("feature adds B");
    repo.git(&["checkout", "-q", "main"]);
    repo.write("f.go", "package p\n\nfunc A() {}\n\nfunc C() {}\n");
    repo.commit("main adds C");
    repo.git(&["checkout", "-q", "feature"]);
    repo
}

#[test]
fn three_dot_reads_base_at_the_merge_base() {
    let repo = diverged_repo();
    // Merge-base semantics: only the branch's own change appears; the
    // C that landed on main after the branch point is not attributed.
    let out = repo.absolem(&["main", "--plain"]);
    assert_eq!(out, "f.go\n  + func B() {}\n");
}

#[test]
fn two_dot_diffs_the_tips_directly() {
    let repo = diverged_repo();
    let out = repo.absolem(&["main..", "--plain"]);
    assert_eq!(out, "f.go\n  + func B() {}\n  - func C() {}\n");
}

#[test]
fn worktree_review_sees_dirty_and_untracked_files() {
    let repo = ScratchRepo::new();
    repo.write("f.go", "package p\n\nfunc A() {}\n");
    repo.commit("base");
    // A dirty edit and a brand-new untracked file, neither committed.
    repo.write("f.go", "package p\n\nfunc A(x int) {}\n");
    repo.write("new.go", "package p\n\nfunc New() {}\n");
    let out = repo.absolem(&["main", "--worktree", "--plain"]);
    assert_eq!(
        out,
        "f.go\n  ~ func A(x int) {}\n      was: func A() {}\n\nnew.go\n  + func New() {}\n"
    );
}

#[test]
fn worktree_review_reads_a_non_utf8_file_lossily() {
    let repo = ScratchRepo::new();
    repo.write("f.go", "package p\n\nfunc A() {}\n");
    repo.commit("base");
    // Not valid UTF-8: committed reads decode it lossily, and the
    // working-tree read must match rather than abort the review.
    std::fs::write(
        repo.dir.join("weird.go"),
        b"package p\n\n// \xff\xfe\nfunc B() {}\n",
    )
    .unwrap();
    let out = repo.absolem(&["main", "--worktree", "--plain"]);
    assert_eq!(out, "weird.go\n  + func B() {}\n");
}

#[test]
fn rename_with_a_signature_change_reviews_under_the_new_path() {
    let repo = ScratchRepo::new();
    repo.write(
        "old.go",
        "package p\n\nfunc A() {}\nfunc Pad1() {}\nfunc Pad2() {}\n",
    );
    repo.commit("base");
    repo.git(&["checkout", "-q", "-b", "feature"]);
    // Rename plus a small change: git reports an R entry, and the
    // review shows the tweak — not a wall of adds and removes, and no
    // phantom deletion of the old path.
    repo.git(&["mv", "old.go", "new.go"]);
    repo.write(
        "new.go",
        "package p\n\nfunc A(x int) {}\nfunc Pad1() {}\nfunc Pad2() {}\n",
    );
    repo.commit("rename and tweak");
    let out = repo.absolem(&["main", "--plain"]);
    assert_eq!(
        out,
        "new.go\n  ~ func A(x int) {}\n      was: func A() {}\n"
    );
}

#[test]
fn runs_identically_from_a_subdirectory() {
    let repo = ScratchRepo::new();
    repo.write("src/lib.rs", "pub fn a() {}\n");
    repo.write("src/nested/deep.rs", "pub fn d() {}\n");
    repo.commit("base");
    repo.git(&["checkout", "-q", "-b", "feature"]);
    repo.write("src/lib.rs", "pub fn a(x: u8) {}\n");
    repo.commit("change");
    let from_root = repo.absolem(&["main", "--plain"]);
    let from_subdir = repo.absolem_in("src/nested", &["main", "--plain"]);
    assert_eq!(from_root, from_subdir);
    assert_eq!(
        from_root,
        "src/lib.rs\n  ~ pub fn a(x: u8) {}\n      was: pub fn a() {}\n"
    );
}

#[test]
fn a_dash_prefixed_ref_is_rejected_before_git_reads_it_as_an_option() {
    let repo = ScratchRepo::new();
    repo.write("a.go", "package p\n");
    repo.commit("base");
    let target = repo.dir.join("injected");
    let arg = format!("--output={}", target.display());
    let stderr = repo.absolem_fails(&["--", &arg]);
    assert!(stderr.contains("is not a commit"), "{stderr}");
    let leftovers: Vec<_> = std::fs::read_dir(&repo.dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("injected"))
        .collect();
    assert_eq!(leftovers.len(), 0, "git wrote {leftovers:?}");
}

#[test]
fn defaults_to_local_main_when_there_is_no_remote() {
    let repo = ScratchRepo::new();
    repo.write("f.go", "package p\n\nfunc A() {}\n");
    repo.commit("base");
    repo.git(&["checkout", "-q", "-b", "feature"]);
    repo.write("f.go", "package p\n\nfunc A() {}\n\nfunc B() {}\n");
    repo.commit("feature");
    // No range argument and no origin: the base falls back to local main.
    let out = repo.absolem(&["--plain"]);
    assert_eq!(out, "f.go\n  + func B() {}\n");
}

#[test]
fn defaults_to_the_branch_origin_head_points_at() {
    let repo = diverged_repo();
    // A remote whose default branch is `develop`, as a clone records it:
    // origin/main is still a fallback candidate, so it must lose.
    repo.git(&["update-ref", "refs/remotes/origin/develop", "main"]);
    repo.git(&["update-ref", "refs/remotes/origin/main", "feature"]);
    repo.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/develop",
    ]);
    let doc: serde_json::Value = serde_json::from_str(&repo.absolem(&["--json"])).unwrap();
    assert_eq!(doc["range"]["base"], "origin/develop");
    assert_eq!(repo.absolem(&["--plain"]), "f.go\n  + func B() {}\n");
}

#[test]
fn body_only_changes_report_an_untouched_surface() {
    let repo = ScratchRepo::new();
    repo.write("f.go", "package p\n\nfunc A() int { return 1 }\n");
    repo.commit("base");
    repo.git(&["checkout", "-q", "-b", "feature"]);
    repo.write("f.go", "package p\n\nfunc A() int { return 2 }\n");
    repo.commit("body only");
    let out = repo.absolem(&["main", "--plain"]);
    assert_eq!(
        out,
        "No structural changes — the API surface is untouched.\n"
    );
}

#[test]
fn plain_is_the_default_when_stdout_is_piped() {
    let repo = ScratchRepo::new();
    repo.write("f.go", "package p\n\nfunc A() {}\n");
    repo.commit("base");
    repo.git(&["checkout", "-q", "-b", "feature"]);
    repo.write("f.go", "package p\n\nfunc A() {}\n\nfunc B() {}\n");
    repo.commit("feature");
    // No --plain: a piped stdout must never start the interactive view.
    let out = repo.absolem(&["main"]);
    assert_eq!(out, "f.go\n  + func B() {}\n");
}

#[test]
fn a_removed_type_lists_the_members_it_took() {
    let repo = ScratchRepo::new();
    repo.write(
        "client.go",
        "package p\n\ntype Client struct {\n\ttimeout int\n}\n\n\
         func (c Client) Close() error { return nil }\n\nfunc Keep() {}\n",
    );
    repo.write(
        "old.go",
        "package p\n\ntype Legacy struct {\n\tName string\n}\n",
    );
    repo.commit("base");
    repo.git(&["checkout", "-q", "-b", "feature"]);
    repo.write("client.go", "package p\n\nfunc Keep() {}\n");
    repo.git(&["rm", "-q", "old.go"]);
    repo.commit("drop the types");
    // A removed composite keeps its members, one level down, in a file
    // that survives and in one that does not.
    assert_eq!(
        repo.absolem(&["main", "--plain"]),
        concat!(
            "client.go\n",
            "  - type Client struct {\n",
            "      - timeout int\n",
            "  - }\n",
            "\n",
            "  - func (c Client) Close() error { return nil }\n",
            "\n",
            "DELETED old.go\n",
            "  - type Legacy struct {\n",
            "      - Name string\n",
            "  - }\n",
        )
    );
    let doc: serde_json::Value = serde_json::from_str(&repo.absolem(&["main", "--json"])).unwrap();
    let client = &doc["files"][0]["items"][0];
    assert_eq!(client["status"], "removed");
    assert_eq!(client["members"][0]["name"], "Client.timeout");
    assert_eq!(client["members"][1]["status"], "removed");
}

/// Whether the machine has the Go language server the semantic tier
/// needs. The end-to-end suite runs everywhere, so the gopls tests skip
/// rather than fail where it is not installed.
fn gopls_present() -> bool {
    Command::new("gopls")
        .arg("version")
        .output()
        .is_ok_and(|output| output.status.success())
}

#[test]
fn a_go_review_resolves_type_references_through_gopls() {
    if !gopls_present() {
        return;
    }
    let repo = ScratchRepo::new();
    repo.write("go.mod", "module example.com/demo\n\ngo 1.22\n");
    repo.write(
        "store/store.go",
        "package store\n\ntype Client struct {\n\taddr string\n}\n",
    );
    repo.write(
        "client.go",
        "package client\n\nimport \"example.com/demo/store\"\n\nfunc Dial() *store.Client { return nil }\n",
    );
    repo.commit("base");
    repo.git(&["checkout", "-q", "-b", "feature"]);
    repo.write(
        "client.go",
        "package client\n\nimport \"example.com/demo/store\"\n\nfunc Dial(addr string) *store.Client { return nil }\n",
    );
    repo.commit("take an address");
    let doc: serde_json::Value = serde_json::from_str(&repo.absolem(&["main", "--json"])).unwrap();
    assert_eq!(doc["tier"], "semantic");
    assert_eq!(doc["resolution"]["refs"], doc["resolution"]["resolved"]);
    let dial = &doc["files"][0]["items"][0];
    assert_eq!(dial["name"], "Dial");
    // The edge points at the definition, not at the name as written.
    assert_eq!(dial["refs"], serde_json::json!(["store.Client"]));
    assert_eq!(
        dial["resolved"],
        serde_json::json!([{ "name": "store.Client", "path": "store/store.go", "line": 3 }])
    );
}

#[test]
fn a_go_tree_without_a_module_stays_syntactic() {
    let repo = ScratchRepo::new();
    repo.write("client.go", "package client\n\ntype Client struct{}\n");
    repo.commit("base");
    repo.git(&["checkout", "-q", "-b", "feature"]);
    repo.write(
        "client.go",
        "package client\n\ntype Client struct{}\n\nfunc Dial() *Client { return nil }\n",
    );
    repo.commit("add Dial");
    let doc: serde_json::Value = serde_json::from_str(&repo.absolem(&["main", "--json"])).unwrap();
    assert_eq!(doc["tier"], "syntactic");
    let dial = &doc["files"][0]["items"][0];
    assert_eq!(dial["refs"], serde_json::json!(["Client"]));
    assert!(dial.get("resolved").is_none());
}

#[test]
fn json_output_is_schema_v3_with_review_metadata() {
    let repo = ScratchRepo::new();
    repo.write(
        "client.go",
        "package p\n\ntype Client struct {\n    timeout int\n}\n",
    );
    repo.commit("base");
    repo.git(&["checkout", "-q", "-b", "feature"]);
    repo.write(
        "client.go",
        "package p\n\ntype Client struct {\n    timeout int\n    retries int\n}\n",
    );
    repo.commit("add a field");
    let out = repo.absolem(&["main", "--json"]);
    let doc: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(doc["version"], 3);
    assert_eq!(doc["absolem"], env!("CARGO_PKG_VERSION"));
    assert_eq!(doc["tier"], "syntactic");
    assert_eq!(
        doc["range"],
        serde_json::json!({ "base": "main", "head": "HEAD", "mode": "..." })
    );
    assert_eq!((&doc["analyzed"], &doc["skipped"]), (&1.into(), &0.into()));
    let file = &doc["files"][0];
    assert_eq!(file["path"], "client.go");
    let block = &file["items"][0];
    // The unchanged struct header carries its members: the untouched
    // field as context, the new one as added.
    assert_eq!(block["status"], "unchanged");
    assert_eq!(block["kind"], "struct");
    assert_eq!(block["members"][0]["status"], "unchanged");
    assert_eq!(block["members"][1]["status"], "added");
    assert_eq!(block["members"][1]["name"], "Client.retries");
}
