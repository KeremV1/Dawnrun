//! The scheduler: which tasks may start now. Pure data, no processes (the executor in `run` does the work).
//!
//! A task is ready when every task it depends on is done. Ready tasks start in plan order while there is room:
//! at most `total` tasks at the same time, and at most `caps[entry]` on one worker entry (a swarm of `count`).
//! A task that fails makes everything that depends on it skipped. When the tasks share one folder
//! (`check_files`), a task whose files overlap with a running task's files waits.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::plan::PlanTask;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum TaskStatus {
    #[default]
    Pending,
    Running,
    Done,
    Failed,
    Skipped,
}

impl TaskStatus {
    pub fn finished(self) -> bool {
        matches!(self, TaskStatus::Done | TaskStatus::Failed | TaskStatus::Skipped)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: String,
    pub deps: Vec<String>,
    pub files: Vec<String>,
    pub status: TaskStatus,
    /// The worker entry the task runs on while it runs.
    pub entry: Option<usize>,
}

impl Node {
    pub fn new(id: &str, deps: &[&str], files: &[&str]) -> Node {
        Node {
            id: id.into(),
            deps: deps.iter().map(|s| s.to_string()).collect(),
            files: files.iter().map(|s| s.to_string()).collect(),
            status: TaskStatus::Pending,
            entry: None,
        }
    }
}

impl From<&PlanTask> for Node {
    fn from(t: &PlanTask) -> Node {
        Node { id: t.id.clone(), deps: t.depends_on.clone(), files: t.files.clone(), status: TaskStatus::Pending, entry: None }
    }
}

fn norm(p: &str) -> String {
    p.trim().replace('\\', "/").trim_start_matches("./").trim_end_matches('/').to_lowercase()
}

/// Two file or folder paths overlap when they are the same or one is inside the other.
pub fn files_overlap(a: &str, b: &str) -> bool {
    let (a, b) = (norm(a), norm(b));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
}

pub fn any_overlap(a: &[String], b: &[String]) -> bool {
    a.iter().any(|x| b.iter().any(|y| files_overlap(x, y)))
}

#[derive(Clone, Debug)]
pub struct Scheduler {
    nodes: Vec<Node>,
    /// Most tasks at the same time.
    total: usize,
    /// Most tasks per worker entry.
    caps: Vec<usize>,
    check_files: bool,
}

impl Scheduler {
    pub fn new(nodes: Vec<Node>, total: usize, caps: Vec<usize>, check_files: bool) -> Scheduler {
        Scheduler { nodes, total: total.max(1), caps, check_files }
    }

    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    pub fn add(&mut self, n: Node) {
        self.nodes.push(n);
    }

    pub fn status(&self, id: &str) -> Option<TaskStatus> {
        self.nodes.iter().find(|n| n.id == id).map(|n| n.status)
    }

    pub fn running(&self) -> usize {
        self.nodes.iter().filter(|n| n.status == TaskStatus::Running).count()
    }

    pub fn running_on(&self, entry: usize) -> usize {
        self.nodes.iter().filter(|n| n.status == TaskStatus::Running && n.entry == Some(entry)).count()
    }

    /// Room for one more task overall.
    pub fn has_room(&self) -> bool {
        self.running() < self.total
    }

    /// Room for one more task on this worker entry.
    pub fn entry_free(&self, entry: usize) -> bool {
        self.caps.get(entry).is_some_and(|c| self.running_on(entry) < *c)
    }

    /// Tasks that may start now, in plan order (at most the free overall room).
    pub fn ready(&self) -> Vec<String> {
        let room = self.total.saturating_sub(self.running());
        let status: BTreeMap<&str, TaskStatus> = self.nodes.iter().map(|n| (n.id.as_str(), n.status)).collect();
        let mut taken: Vec<&Node> = self.nodes.iter().filter(|n| n.status == TaskStatus::Running).collect();
        let mut out = Vec::new();
        for n in &self.nodes {
            if out.len() >= room {
                break;
            }
            if n.status != TaskStatus::Pending || !n.deps.iter().all(|d| status.get(d.as_str()) == Some(&TaskStatus::Done)) {
                continue;
            }
            if self.check_files && taken.iter().any(|r| any_overlap(&r.files, &n.files)) {
                continue;
            }
            taken.push(n);
            out.push(n.id.clone());
        }
        out
    }

    pub fn start(&mut self, id: &str, entry: usize) {
        if let Some(n) = self.nodes.iter_mut().find(|n| n.id == id) {
            n.status = TaskStatus::Running;
            n.entry = Some(entry);
        }
    }

    /// Puts a running task back (it could not start or its run was interrupted).
    pub fn requeue(&mut self, id: &str) {
        if let Some(n) = self.nodes.iter_mut().find(|n| n.id == id) {
            n.status = TaskStatus::Pending;
            n.entry = None;
        }
    }

    /// Everything that depends on `old` also waits for `new` (a conflict fix that must land first).
    pub fn redirect_dependents(&mut self, old: &str, new: &str) {
        for n in self.nodes.iter_mut().filter(|n| n.id != new && n.deps.iter().any(|d| d == old) && !n.deps.iter().any(|d| d == new)) {
            n.deps.push(new.to_string());
        }
    }

    /// A task ended. On failure everything that depends on it (directly or not) is skipped; their ids are returned.
    pub fn finish(&mut self, id: &str, ok: bool) -> Vec<String> {
        if let Some(n) = self.nodes.iter_mut().find(|n| n.id == id) {
            n.status = if ok { TaskStatus::Done } else { TaskStatus::Failed };
            n.entry = None;
        }
        let mut skipped = Vec::new();
        if !ok {
            loop {
                let bad: Vec<String> = self.nodes.iter().filter(|n| matches!(n.status, TaskStatus::Failed | TaskStatus::Skipped)).map(|n| n.id.clone()).collect();
                let next: Vec<String> = self
                    .nodes
                    .iter()
                    .filter(|n| n.status == TaskStatus::Pending && n.deps.iter().any(|d| bad.contains(d)))
                    .map(|n| n.id.clone())
                    .collect();
                if next.is_empty() {
                    break;
                }
                for n in self.nodes.iter_mut().filter(|n| next.contains(&n.id)) {
                    n.status = TaskStatus::Skipped;
                }
                skipped.extend(next);
            }
        }
        skipped
    }

    /// Nothing runs and nothing can ever start (all finished, or the rest waits on nothing that will happen).
    pub fn is_finished(&self) -> bool {
        self.running() == 0 && self.ready().is_empty()
    }

    pub fn all_done(&self) -> bool {
        self.nodes.iter().all(|n| n.status == TaskStatus::Done)
    }

    /// The tasks by wave: wave 0 has no dependencies, wave n depends on waves before it. Shows the plan's shape.
    pub fn waves(&self) -> Vec<Vec<String>> {
        let level = levels(&self.nodes);
        let max = level.values().copied().max().map_or(0, |m| m + 1);
        let mut out = vec![Vec::new(); max];
        for n in &self.nodes {
            if let Some(l) = level.get(&n.id) {
                out[*l].push(n.id.clone());
            }
        }
        out
    }
}

/// Wave number of every task (dependencies that do not exist or form a cycle are ignored).
pub fn levels(nodes: &[Node]) -> BTreeMap<String, usize> {
    let mut level: BTreeMap<String, usize> = BTreeMap::new();
    let mut left: Vec<&Node> = nodes.iter().collect();
    while !left.is_empty() {
        let before = left.len();
        left.retain(|n| {
            let known: Vec<&String> = n.deps.iter().filter(|d| nodes.iter().any(|x| &x.id == *d)).collect();
            if known.iter().all(|d| level.contains_key(*d)) {
                let l = known.iter().map(|d| level[*d] + 1).max().unwrap_or(0);
                level.insert(n.id.clone(), l);
                false
            } else {
                true
            }
        });
        if left.len() == before {
            break;
        }
    }
    level
}

/// How many tasks may run at the same time: `team.maxParallel` when set, else the number of workers (the
/// sum of the pool's counts; `auto_default` for an automatic pool); never more than `cap`
/// (`team.orchestraMaxParallel`).
pub fn total_limit(max_parallel: usize, pool_total: Option<u32>, auto_default: usize, cap: usize) -> usize {
    let cap = cap.clamp(1, super::HARD_MAX as usize);
    let base = if max_parallel > 0 { max_parallel } else { pool_total.map_or(auto_default.min(cap), |n| n as usize) };
    base.clamp(1, cap)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diamond() -> Vec<Node> {
        vec![Node::new("a", &[], &[]), Node::new("b", &["a"], &[]), Node::new("c", &["a"], &[]), Node::new("d", &["b", "c"], &[])]
    }

    #[test]
    fn waves_of_a_diamond() {
        let s = Scheduler::new(diamond(), 4, vec![4], false);
        assert_eq!(s.waves(), vec![vec!["a"], vec!["b", "c"], vec!["d"]]);
    }

    #[test]
    fn ready_follows_dependencies_and_room() {
        let mut s = Scheduler::new(diamond(), 4, vec![4], false);
        assert_eq!(s.ready(), ["a"]);
        s.start("a", 0);
        assert!(s.ready().is_empty());
        s.finish("a", true);
        assert_eq!(s.ready(), ["b", "c"]);
        // total limit 1: one at a time
        let mut s = Scheduler::new(diamond(), 1, vec![1], false);
        s.start("a", 0);
        s.finish("a", true);
        assert_eq!(s.ready(), ["b"]);
        s.start("b", 0);
        assert!(s.ready().is_empty());
        assert!(!s.has_room());
    }

    #[test]
    fn swarm_limit_per_entry() {
        let nodes: Vec<Node> = (1..=5).map(|i| Node::new(&format!("t{i}"), &[], &[])).collect();
        let mut s = Scheduler::new(nodes, 8, vec![3, 1], false);
        for id in ["t1", "t2", "t3"] {
            assert!(s.entry_free(0));
            s.start(id, 0);
        }
        assert!(!s.entry_free(0));
        assert!(s.entry_free(1));
        assert_eq!(s.running_on(0), 3);
        s.finish("t1", true);
        assert!(s.entry_free(0));
        assert!(!s.entry_free(7), "an entry that does not exist has no room");
    }

    #[test]
    fn failure_skips_the_dependents_only() {
        let mut nodes = diamond();
        nodes.push(Node::new("e", &[], &[]));
        let mut s = Scheduler::new(nodes, 4, vec![4], false);
        s.start("a", 0);
        let skipped = s.finish("a", false);
        assert_eq!(skipped, ["b", "c", "d"]);
        assert_eq!(s.ready(), ["e"]);
        s.start("e", 0);
        s.finish("e", true);
        assert!(s.is_finished() && !s.all_done());
    }

    #[test]
    fn shared_folder_overlap_waits() {
        let nodes = vec![Node::new("a", &[], &["src/"]), Node::new("b", &[], &["src/main.rs"]), Node::new("c", &[], &["docs/x.md"])];
        let mut s = Scheduler::new(nodes, 8, vec![8], true);
        // b overlaps a, c does not
        assert_eq!(s.ready(), ["a", "c"]);
        s.start("a", 0);
        s.start("c", 0);
        assert!(s.ready().is_empty());
        s.finish("a", true);
        assert_eq!(s.ready(), ["b"]);
        assert!(files_overlap("./src\\lib", "src/lib/mod.rs") && !files_overlap("src/a", "src/ab") && !files_overlap("", "x"));
    }

    #[test]
    fn total_limit_rules() {
        assert_eq!(total_limit(0, Some(5), 4, 6), 5);
        assert_eq!(total_limit(0, Some(30), 4, 6), 6);
        assert_eq!(total_limit(0, Some(30), 4, 12), 12);
        assert_eq!(total_limit(2, Some(5), 4, 6), 2);
        assert_eq!(total_limit(0, None, 4, 6), 4);
        assert_eq!(total_limit(0, None, 3, 1), 1);
        assert_eq!(total_limit(0, Some(0), 4, 6), 1);
    }
}
