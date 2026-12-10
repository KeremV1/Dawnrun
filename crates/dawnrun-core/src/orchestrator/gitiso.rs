//! Isolation through git worktrees (the `git` CLI; nothing here touches the user's current branch or folder).
//!
//! ```text
//! <repo>/.dawnrun-worktrees/<job>/_integration   branch  dawnrun/<job>             the merged result
//! <repo>/.dawnrun-worktrees/<job>/<task>         branch  dawnrun-task/<job>/<task>  one writing task
//! ```
//!
//! A task works in its own worktree cut from the integration branch's current tip; when it ends its changes are
//! committed there and merged into the integration branch, one at a time. A merge conflict is not resolved here:
//! [`Repo::prepare_conflict_fix`] sets up a worktree with the conflicted merge in progress for an agent to resolve.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// The folder (inside the repository) the worktrees live in.
pub const WORKTREES: &str = ".dawnrun-worktrees";
pub const INTEGRATION: &str = "_integration";
/// Build and test leftovers left out of a task's commit, as git pathspecs (unless the repository tracks them,
/// they would show up as the worker's work: bytecode after running Python tests, installed packages).
const JUNK: &[&str] = &[
    ":(exclude,glob)**/__pycache__/**",
    ":(exclude,glob)**/*.pyc",
    ":(exclude,glob)**/node_modules/**",
    ":(exclude,glob)**/.pytest_cache/**",
    ":(exclude,glob)**/.DS_Store",
];

fn run(dir: &Path, ident: &[String], args: &[&str]) -> std::io::Result<Output> {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).args(ident).args(args);
    c.env("GIT_TERMINAL_PROMPT", "0").env("GIT_OPTIONAL_LOCKS", "0").stdin(Stdio::null());
    crate::agents::no_window(&mut c);
    c.output()
}

/// stdout (trimmed) of a successful git command, else its stderr.
fn git(dir: &Path, ident: &[String], args: &[&str]) -> Result<String, String> {
    let o = run(dir, ident, args).map_err(|e| format!("git: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
    } else {
        let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
        let out = String::from_utf8_lossy(&o.stdout).trim().to_string();
        Err(if err.is_empty() { out } else { err })
    }
}

/// The repository the job's folder is in.
#[derive(Clone, Debug)]
pub struct Repo {
    /// The repository's top folder.
    pub top: PathBuf,
    /// The job folder relative to `top` (empty when the job folder is the top).
    pub rel: PathBuf,
    ident: Vec<String>,
}

#[derive(Debug, PartialEq)]
pub enum MergeResult {
    Merged,
    Conflict { files: Vec<String> },
    Failed(String),
}

fn norm_path(p: &str) -> PathBuf {
    PathBuf::from(p.trim().trim_start_matches(r"\\?\"))
}

/// The repository around `cwd`; None when git is missing, the folder is not in a repository or the repository has no commit yet.
pub fn detect(cwd: &Path) -> Option<Repo> {
    let top = git(cwd, &[], &["rev-parse", "--show-toplevel"]).ok()?;
    git(cwd, &[], &["rev-parse", "--verify", "-q", "HEAD"]).ok()?;
    let top = norm_path(&top);
    let canon = |p: &Path| std::fs::canonicalize(p).map(|c| norm_path(&c.to_string_lossy())).unwrap_or_else(|_| p.to_path_buf());
    let (ctop, ccwd) = (canon(&top), canon(cwd));
    let rel = ccwd.strip_prefix(&ctop).map(Path::to_path_buf).unwrap_or_default();
    // a user without a git identity still gets commits
    let has_id = git(&top, &[], &["config", "user.email"]).is_ok_and(|e| !e.is_empty());
    let ident = if has_id {
        vec![]
    } else {
        ["-c", "user.name=Dawnrun", "-c", "user.email=dawnrun@localhost"].iter().map(|s| s.to_string()).collect()
    };
    let mut ident = ident;
    ident.extend(["-c", "commit.gpgsign=false"].iter().map(|s| s.to_string()));
    Some(Repo { top, rel, ident })
}

impl Repo {
    fn git(&self, dir: &Path, args: &[&str]) -> Result<String, String> {
        git(dir, &self.ident, args)
    }

    pub fn head(&self) -> Result<String, String> {
        self.git(&self.top, &["rev-parse", "HEAD"])
    }

    /// The user's folder has uncommitted changes (they are not part of what the workers start from).
    pub fn is_dirty(&self) -> bool {
        self.git(&self.top, &["status", "--porcelain", "--untracked-files=no"]).is_ok_and(|s| !s.is_empty())
    }

    pub fn job_root(&self, job: &str) -> PathBuf {
        self.top.join(WORKTREES).join(job)
    }

    /// Where an agent works inside a worktree (the job folder's place in it).
    pub fn work_dir(&self, worktree: &Path) -> PathBuf {
        worktree.join(&self.rel)
    }

    pub fn integration_branch(job: &str) -> String {
        format!("dawnrun/{job}")
    }

    pub fn task_branch(job: &str, task: &str) -> String {
        format!("dawnrun-task/{job}/{task}")
    }

    pub fn branch_exists(&self, branch: &str) -> bool {
        self.git(&self.top, &["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")]).is_ok()
    }

    /// `.dawnrun-worktrees/` goes into the repository's `info/exclude`, so it never shows up as untracked.
    pub fn exclude_worktrees(&self) {
        let Ok(p) = self.git(&self.top, &["rev-parse", "--git-path", "info/exclude"]) else { return };
        let p = norm_path(&p);
        let path = if p.is_absolute() { p } else { self.top.join(p) };
        let line = format!("{WORKTREES}/");
        let old = std::fs::read_to_string(&path).unwrap_or_default();
        if old.lines().any(|l| l.trim() == line) {
            return;
        }
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let sep = if old.is_empty() || old.ends_with('\n') { "" } else { "\n" };
        let _ = std::fs::write(&path, format!("{old}{sep}{line}\n"));
    }

    /// The integration worktree on branch `dawnrun/<job>`: created from `base` when the branch is new,
    /// checked out as it is when it already exists (a resumed job). Returns the worktree folder.
    pub fn add_integration(&self, job: &str, branch: &str, base: &str) -> Result<PathBuf, String> {
        self.exclude_worktrees();
        let dir = self.job_root(job).join(INTEGRATION);
        let _ = std::fs::create_dir_all(self.job_root(job));
        self.prune();
        if dir.exists() {
            return Ok(dir);
        }
        let d = dir.to_string_lossy().into_owned();
        if self.branch_exists(branch) {
            self.git(&self.top, &["worktree", "add", &d, branch])?;
        } else {
            self.git(&self.top, &["worktree", "add", "-b", branch, &d, base])?;
        }
        Ok(dir)
    }

    /// A worktree for a task on a new branch cut from `from` (a branch or commit). A leftover of an earlier
    /// attempt is removed first.
    pub fn add_task_worktree(&self, job: &str, task: &str, from: &str) -> Result<(PathBuf, String), String> {
        let dir = self.job_root(job).join(task);
        let branch = Repo::task_branch(job, task);
        self.remove_worktree(&dir);
        self.delete_branch(&branch);
        self.git(&self.top, &["worktree", "add", "-b", &branch, &dir.to_string_lossy(), from])?;
        Ok((dir, branch))
    }

    /// [`add_task_worktree`](Self::add_task_worktree) on the branch an earlier attempt left unfinished work on,
    /// brought up to date with `from`. Without such a branch a new one is cut.
    pub fn reopen_task_worktree(&self, job: &str, task: &str, from: &str) -> Result<(PathBuf, String), String> {
        let dir = self.job_root(job).join(task);
        let branch = Repo::task_branch(job, task);
        if !self.branch_exists(&branch) {
            return self.add_task_worktree(job, task, from);
        }
        self.remove_worktree(&dir);
        self.git(&self.top, &["worktree", "add", &dir.to_string_lossy(), &branch])?;
        // a conflict with the newer work shows up again when the finished task is merged, and is handled there
        if self.git(&dir, &["merge", "--no-edit", from]).is_err() {
            let _ = self.git(&dir, &["merge", "--abort"]);
        }
        Ok((dir, branch))
    }

    /// Commits the unfinished work of a task that was cut short to its branch, so it outlives the worktree.
    /// True when the branch then holds anything `from` does not.
    pub fn save_partial(&self, dir: &Path, from: &str, msg: &str) -> bool {
        // only in a real worktree: in a plain folder git would act on the user's own repository
        if !dir.join(".git").exists() {
            return false;
        }
        let _ = self.commit_all(dir, msg);
        self.git(dir, &["rev-list", "--count", &format!("{from}..HEAD")]).is_ok_and(|n| n.trim() != "0")
    }

    /// Commits everything in a worktree. Ok(true) when there was something to commit.
    pub fn commit_all(&self, dir: &Path, msg: &str) -> Result<bool, String> {
        // build and test leftovers a worker leaves behind (bytecode, installed packages) are not its work
        let mut args = vec!["add", "-A", "--", "."];
        args.extend_from_slice(JUNK);
        self.git(dir, &args)?;
        // nothing staged: `diff --cached --quiet` exits 0
        if self.git(dir, &["diff", "--cached", "--quiet"]).is_ok() {
            return Ok(false);
        }
        self.git(dir, &["commit", "-q", "--no-verify", "-m", msg])?;
        Ok(true)
    }

    fn unmerged(&self, dir: &Path) -> Vec<String> {
        self.git(dir, &["diff", "--name-only", "--diff-filter=U"]).unwrap_or_default().lines().map(str::to_string).collect()
    }

    /// Merges `branch` into the integration worktree. A conflict is rolled back and reported.
    pub fn merge(&self, integration: &Path, branch: &str, msg: &str) -> MergeResult {
        // something an agent left behind in the integration folder must not block the merge
        if let Err(e) = self.commit_all(integration, "Leftover changes in the integration folder") {
            return MergeResult::Failed(e);
        }
        match self.git(integration, &["merge", "--no-ff", "--no-edit", "-m", msg, branch]) {
            Ok(_) => MergeResult::Merged,
            Err(e) => {
                let files = self.unmerged(integration);
                let _ = self.git(integration, &["merge", "--abort"]);
                if files.is_empty() { MergeResult::Failed(e) } else { MergeResult::Conflict { files } }
            }
        }
    }

    /// A worktree on a new branch from `from` with `conflicting` merged in and left conflicted. Returns the
    /// folder, its branch and the conflicting files.
    pub fn prepare_conflict_fix(&self, job: &str, fix: &str, from: &str, conflicting: &str) -> Result<(PathBuf, String, Vec<String>), String> {
        let (dir, branch) = self.add_task_worktree(job, fix, from)?;
        // exit code 1 with conflicts is the expected outcome
        let _ = self.git(&dir, &["merge", "--no-commit", "--no-ff", conflicting]);
        let files = self.unmerged(&dir);
        Ok((dir, branch, files))
    }

    /// Completes the merge the fixer resolved. Err when conflict markers are still in the files.
    pub fn finish_conflict_fix(&self, dir: &Path, files: &[String]) -> Result<(), String> {
        for f in files {
            let text = std::fs::read_to_string(dir.join(f)).unwrap_or_default();
            if text.lines().any(|l| l.starts_with("<<<<<<< ") || l.starts_with(">>>>>>> ")) {
                return Err(format!("conflict markers are still in {f}"));
            }
        }
        self.git(dir, &["add", "-A"])?;
        if self.git(dir, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_ok() {
            self.git(dir, &["commit", "-q", "--no-verify", "--no-edit"])?;
        } else {
            self.commit_all(dir, "Resolve merge conflict")?;
        }
        Ok(())
    }

    /// `git diff --stat` and the diff itself between `base` and the integration branch's tip, the diff cut at `max` characters.
    pub fn diff(&self, integration: &Path, base: &str, max: usize) -> (String, String) {
        let stat = self.git(integration, &["diff", "--stat", base, "HEAD"]).unwrap_or_default();
        let mut full = self.git(integration, &["diff", base, "HEAD"]).unwrap_or_default();
        if full.chars().count() > max {
            full = full.chars().take(max).collect::<String>() + "\n… (diff cut)";
        }
        (stat, full)
    }

    pub fn prune(&self) {
        let _ = self.git(&self.top, &["worktree", "prune"]);
    }

    pub fn remove_worktree(&self, dir: &Path) {
        if dir.exists() {
            let _ = self.git(&self.top, &["worktree", "remove", "--force", &dir.to_string_lossy()]);
            if dir.exists() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
        self.prune();
    }

    pub fn delete_branch(&self, branch: &str) {
        if self.branch_exists(branch) {
            let _ = self.git(&self.top, &["branch", "-D", branch]);
        }
    }

    /// Removes every worktree of the job and the task branches (not the integration branch: the result stays).
    pub fn cleanup_job(&self, job: &str, keep: &[String]) {
        let root = self.job_root(job);
        if let Ok(rd) = std::fs::read_dir(&root) {
            for e in rd.flatten() {
                self.remove_worktree(&e.path());
            }
        }
        let _ = std::fs::remove_dir_all(&root);
        self.prune();
        let prefix = format!("refs/heads/dawnrun-task/{job}/");
        if let Ok(list) = self.git(&self.top, &["for-each-ref", "--format=%(refname)", &prefix]) {
            for r in list.lines() {
                if let Some(b) = r.strip_prefix("refs/heads/").filter(|b| !keep.iter().any(|k| k == b)) {
                    self.delete_branch(b);
                }
            }
        }
        // an empty .dawnrun-worktrees folder goes too
        let _ = std::fs::remove_dir(self.top.join(WORKTREES));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn have_git() -> bool {
        Command::new("git").arg("--version").output().is_ok_and(|o| o.status.success())
    }

    /// A repository with one commit holding `a.txt`.
    pub fn temp_repo() -> Option<(tempfile::TempDir, PathBuf)> {
        if !have_git() {
            eprintln!("SKIP: git not found");
            return None;
        }
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("repo");
        std::fs::create_dir_all(&dir).unwrap();
        for a in [&["init", "-q"][..], &["config", "user.email", "t@example.com"], &["config", "user.name", "T"], &["config", "commit.gpgsign", "false"]] {
            git(&dir, &[], a).unwrap();
        }
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        git(&dir, &[], &["add", "-A"]).unwrap();
        git(&dir, &[], &["commit", "-q", "-m", "init"]).unwrap();
        Some((tmp, dir))
    }

    /// A file's text with Windows line endings (git's autocrlf) turned into plain ones.
    pub fn read_lf(p: &Path) -> String {
        std::fs::read_to_string(p).unwrap().replace("\r\n", "\n")
    }

    #[test]
    fn commits_leave_build_leftovers_out() {
        let Some((_tmp, dir)) = temp_repo() else { return };
        let r = detect(&dir).unwrap();
        std::fs::create_dir_all(dir.join("calc/__pycache__")).unwrap();
        std::fs::write(dir.join("calc/__pycache__/sub.cpython-313.pyc"), "x").unwrap();
        // only leftovers: nothing to commit
        assert_eq!(r.commit_all(&dir, "leftovers"), Ok(false));
        std::fs::write(dir.join("calc/sub.py"), "def sub(a, b):
    return a - b
").unwrap();
        assert_eq!(r.commit_all(&dir, "sub"), Ok(true));
        let files = git(&dir, &[], &["ls-files"]).unwrap();
        assert!(files.contains("calc/sub.py"), "{files}");
        assert!(!files.contains("__pycache__"), "{files}");
    }

    #[test]
    fn detect_needs_a_repository_with_a_commit() {
        let Some((tmp, dir)) = temp_repo() else { return };
        let r = detect(&dir).unwrap();
        assert!(r.rel.as_os_str().is_empty() && !r.is_dirty());
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        assert_eq!(detect(&sub).unwrap().rel, PathBuf::from("sub"));
        let plain = tmp.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert!(detect(&plain).is_none());
        let empty = tmp.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        git(&empty, &[], &["init", "-q"]).unwrap();
        assert!(detect(&empty).is_none(), "no commit yet");
    }

    #[test]
    fn two_tasks_merge_into_the_integration_branch() {
        let Some((_tmp, dir)) = temp_repo() else { return };
        let r = detect(&dir).unwrap();
        let base = r.head().unwrap();
        let integ = r.add_integration("j1", &Repo::integration_branch("j1"), &base).unwrap();
        assert!(integ.ends_with(INTEGRATION));
        let ib = Repo::integration_branch("j1");
        let (d1, b1) = r.add_task_worktree("j1", "t1", &ib).unwrap();
        let (d2, b2) = r.add_task_worktree("j1", "t2", &ib).unwrap();
        std::fs::write(d1.join("one.txt"), "from t1").unwrap();
        std::fs::write(d2.join("two.txt"), "from t2").unwrap();
        assert!(r.commit_all(&d1, "t1").unwrap() && r.commit_all(&d2, "t2").unwrap());
        assert!(!r.commit_all(&d1, "again").unwrap(), "nothing new to commit");
        assert_eq!(r.merge(&integ, &b1, "merge t1"), MergeResult::Merged);
        assert_eq!(r.merge(&integ, &b2, "merge t2"), MergeResult::Merged);
        assert!(integ.join("one.txt").exists() && integ.join("two.txt").exists() && integ.join("a.txt").exists());
        // the user's folder and branch are untouched
        assert!(!dir.join("one.txt").exists());
        assert_eq!(r.head().unwrap(), base);
        let (stat, diff) = r.diff(&integ, &base, 10_000);
        assert!(stat.contains("one.txt") && diff.contains("from t2"));
        // excluded from the user's status
        assert_eq!(git(&dir, &[], &["status", "--porcelain"]).unwrap(), "");
        r.cleanup_job("j1", &[]);
        assert!(!dir.join(WORKTREES).exists());
        assert!(r.branch_exists(&ib) && !r.branch_exists(&b1) && !r.branch_exists(&b2));
        // the branch holds both files
        assert!(git(&dir, &[], &["ls-tree", "-r", "--name-only", &ib]).unwrap().contains("two.txt"));
        // a resumed job gets its worktree back on the same branch
        let again = r.add_integration("j1", &Repo::integration_branch("j1"), &base).unwrap();
        assert!(again.join("one.txt").exists());
        r.cleanup_job("j1", &[]);
    }

    #[test]
    fn a_conflict_is_reported_and_rolled_back_then_fixed_in_its_own_worktree() {
        let Some((_tmp, dir)) = temp_repo() else { return };
        let r = detect(&dir).unwrap();
        let base = r.head().unwrap();
        let integ = r.add_integration("j2", &Repo::integration_branch("j2"), &base).unwrap();
        let ib = Repo::integration_branch("j2");
        let (d1, b1) = r.add_task_worktree("j2", "t1", &ib).unwrap();
        let (d2, b2) = r.add_task_worktree("j2", "t2", &ib).unwrap();
        std::fs::write(d1.join("a.txt"), "one\nTWO FROM T1\nthree\n").unwrap();
        std::fs::write(d2.join("a.txt"), "one\nTWO FROM T2\nthree\n").unwrap();
        r.commit_all(&d1, "t1").unwrap();
        r.commit_all(&d2, "t2").unwrap();
        assert_eq!(r.merge(&integ, &b1, "m1"), MergeResult::Merged);
        let c = r.merge(&integ, &b2, "m2");
        assert_eq!(c, MergeResult::Conflict { files: vec!["a.txt".into()] });
        // rolled back: the integration folder is clean and has t1's version
        assert_eq!(read_lf(&integ.join("a.txt")), "one\nTWO FROM T1\nthree\n");
        assert_eq!(git(&integ, &[], &["status", "--porcelain"]).unwrap(), "");
        // the fix worktree holds the conflicted merge
        let (fd, fb, files) = r.prepare_conflict_fix("j2", "fix-t2", &ib, &b2).unwrap();
        assert_eq!(files, ["a.txt"]);
        assert!(r.finish_conflict_fix(&fd, &files).unwrap_err().contains("markers"));
        std::fs::write(fd.join("a.txt"), "one\nTWO FROM BOTH\nthree\n").unwrap();
        r.finish_conflict_fix(&fd, &files).unwrap();
        assert_eq!(r.merge(&integ, &fb, "m-fix"), MergeResult::Merged);
        assert_eq!(read_lf(&integ.join("a.txt")), "one\nTWO FROM BOTH\nthree\n");
        r.cleanup_job("j2", &[]);
    }
}
