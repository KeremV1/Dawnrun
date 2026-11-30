use std::path::Path;
use std::process::Command;

use dawnrun_core::snapshot::{self, Kind};

fn have_git() -> bool {
    Command::new("git").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

fn write(p: &Path, text: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn own_git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git").current_dir(dir).args(args).output().unwrap();
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn before_after_list_changes_export_restore() {
    if !have_git() {
        eprintln!("git missing, skipped");
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let cwd = t.path().join("proj");
    std::fs::create_dir_all(&cwd).unwrap();
    // The user's own repository must stay untouched.
    own_git(&cwd, &["init", "-q"]);
    write(&cwd.join("a.txt"), "one");
    write(&cwd.join("sub/b.txt"), "bee");
    write(&cwd.join("node_modules/x"), "dep");
    let head_before = own_git(&cwd, &["status", "--short"]);
    let own_refs = own_git(&cwd, &["rev-parse", "--git-dir"]);

    let before = snapshot::take(&cwd, "j1", Kind::Before, "My job").unwrap().unwrap();
    assert_eq!(before.kind, "before");
    assert_eq!(before.job_id, "j1");
    assert_eq!(before.title, "My job");
    assert_eq!(before.files, 2, "node_modules is excluded");
    assert_eq!(before.parent, "");

    // the "agent" revises the folder
    write(&cwd.join("a.txt"), "two");
    std::fs::remove_file(cwd.join("sub/b.txt")).unwrap();
    write(&cwd.join("c.txt"), "new");
    let work = snapshot::changes(&cwd, &before.commit, "work");
    let st = |p: &str| work.iter().find(|c| c.path == p).map(|c| c.status.clone());
    assert_eq!(st("a.txt").as_deref(), Some("M"));
    assert_eq!(st("sub/b.txt").as_deref(), Some("D"));
    assert_eq!(st("c.txt").as_deref(), Some("A"));

    let after = snapshot::take(&cwd, "j1", Kind::After, "My job").unwrap().unwrap();
    assert_eq!(after.files, 3);
    assert_eq!(after.parent, before.commit);
    let all = snapshot::list(&cwd, Some("j1"));
    assert_eq!(all.iter().map(|s| s.kind.as_str()).collect::<Vec<_>>(), ["after", "before"]);
    assert!(snapshot::list(&cwd, Some("other")).is_empty());
    let diff = snapshot::changes(&cwd, &before.commit, &after.commit);
    assert_eq!(diff.len(), 3);
    assert_eq!(snapshot::changes(&cwd, "", &before.commit).len(), 2);

    // export: old content in a new folder, existing destination refused
    let dest = t.path().join("export");
    snapshot::export(&cwd, &before.commit, &dest).unwrap();
    assert_eq!(std::fs::read_to_string(dest.join("a.txt")).unwrap(), "one");
    assert_eq!(std::fs::read_to_string(dest.join("sub/b.txt")).unwrap(), "bee");
    assert!(!dest.join("c.txt").exists());
    assert!(snapshot::export(&cwd, &before.commit, &dest).is_err());

    // restore
    snapshot::restore(&cwd, "j1", &before.commit).unwrap();
    assert_eq!(std::fs::read_to_string(cwd.join("a.txt")).unwrap(), "one");
    assert_eq!(std::fs::read_to_string(cwd.join("sub/b.txt")).unwrap(), "bee");
    assert!(!cwd.join("c.txt").exists());
    assert!(cwd.join("node_modules/x").exists());
    assert!(cwd.join(".git").is_dir());
    let kinds: Vec<String> = snapshot::list(&cwd, None).into_iter().map(|s| s.kind).collect();
    assert_eq!(kinds[0], "before-restore");
    // ... and the restore itself can be undone
    let saved = snapshot::list(&cwd, None).remove(0);
    snapshot::restore(&cwd, "j1", &saved.commit).unwrap();
    assert_eq!(std::fs::read_to_string(cwd.join("a.txt")).unwrap(), "two");
    assert!(cwd.join("c.txt").exists());

    // the user's own repository is unchanged
    assert_eq!(own_git(&cwd, &["rev-parse", "--git-dir"]), own_refs);
    assert!(own_git(&cwd, &["status", "--short"]).contains("a.txt"));
    assert!(!head_before.is_empty());
    assert!(own_git(&cwd, &["log", "--oneline"]).is_empty(), "no commits in the user's repo");
}

#[test]
fn missing_folder_is_skipped() {
    let t = tempfile::tempdir().unwrap();
    assert!(snapshot::take(&t.path().join("nope"), "j", Kind::Before, "x").unwrap().is_none());
    assert!(snapshot::list(&t.path().join("nope"), None).is_empty());
}
