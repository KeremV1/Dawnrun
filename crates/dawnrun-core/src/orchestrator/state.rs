//! `orchestra.json`: everything the window shows about an orchestrator job (plan, waves, tasks, review, test),
//! rewritten atomically after every change.
//!
//! Files in `<queue>/Logs/.data/orchestra/<job id>/`:
//! `orchestra.json` the state below · `plan.json` the validated plan · `approval.json` the answer to a plan awaiting approval.

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::plan::{Plan, PlanTask, Size};
use super::schedule::TaskStatus;
use crate::capabilities::{Capability, Pick};
use crate::paths::QueuePaths;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    #[default]
    Planning,
    AwaitingApproval,
    Running,
    Verifying,
    Done,
    Failed,
    Stopped,
    Rejected,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum TaskKind {
    #[default]
    Plan,
    /// A second try by the lead after a worker failed.
    Retry,
    /// A task made from a reviewer's issue or a failing test.
    Repair,
    /// Resolves a merge conflict.
    Conflict,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct TaskState {
    pub id: String,
    pub title: String,
    pub capability: Option<Capability>,
    pub depends_on: Vec<String>,
    pub files: Vec<String>,
    pub size: Size,
    pub kind: TaskKind,
    pub status: TaskStatus,
    /// Wave number (0 = no dependencies); repair tasks come after the plan's waves.
    pub wave: u32,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The pick that was wanted when it could not be used.
    pub substituted_from: Option<Pick>,
    pub reason: Option<String>,
    pub started: Option<String>,
    pub finished: Option<String>,
    /// The task's git branch (isolated tasks).
    pub branch: Option<String>,
    pub merged: bool,
    /// What the worker reported, shortened.
    pub summary: String,
    pub attempts: u32,
    /// An earlier attempt was cut short (quota, stop, failure) and left unfinished work: on the task's branch
    /// (git) or in the shared folder. The next attempt goes on from it.
    pub partial: bool,
    /// What the worker is asked to do (plan tasks: the plan's prompt).
    pub prompt: String,
    /// Extra text for the worker (conflict details, a repair's background).
    pub extra: String,
    /// For a conflict fix: the task whose merge it resolves.
    pub origin: Option<String>,
}

impl TaskState {
    pub fn from_plan(t: &PlanTask, wave: u32) -> TaskState {
        TaskState {
            id: t.id.clone(),
            title: t.title.clone(),
            capability: Some(t.capability),
            depends_on: t.depends_on.clone(),
            files: t.files.clone(),
            size: t.size,
            wave,
            prompt: t.prompt.clone(),
            ..TaskState::default()
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ReviewState {
    pub round: u32,
    pub reviewer: Option<Pick>,
    pub ok: bool,
    pub issues: Vec<String>,
    /// No reviewer could be run or none gave a usable answer: the result was not reviewed.
    pub skipped: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct TestState {
    pub command: String,
    pub ok: bool,
    pub round: u32,
    /// The end of the command's output.
    pub output: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct OrchestraState {
    pub version: u32,
    pub job_id: String,
    pub title: String,
    pub phase: Phase,
    pub lead: Option<Pick>,
    /// "git" | "shared"
    pub isolation: String,
    /// The branch left for the user (git isolation).
    pub branch: Option<String>,
    /// The commit the work started from (git isolation).
    pub base: Option<String>,
    /// The folder of the integration worktree while the job runs.
    pub integration: Option<String>,
    pub plan: Option<Plan>,
    pub tasks: Vec<TaskState>,
    /// Review/test repair rounds used (at most 2).
    pub repair_rounds: u32,
    /// Merge-conflict fixes per original task id.
    pub conflict_rounds: std::collections::BTreeMap<String, u32>,
    pub review: Option<ReviewState>,
    pub test: Option<TestState>,
    pub summary: String,
    pub error: Option<String>,
    pub started: Option<String>,
    pub updated: Option<String>,
    pub finished: Option<String>,
    /// The planning conversation and the rejected-plan reason, for the window.
    pub note: Option<String>,
    /// The snapshot of the folder before the job (shared isolation: the review compares with it).
    pub base_snapshot: Option<String>,
}

pub fn job_dir(qp: &QueuePaths, job: &str) -> PathBuf {
    qp.data.join("orchestra").join(job)
}

pub fn state_file(qp: &QueuePaths, job: &str) -> PathBuf {
    job_dir(qp, job).join("orchestra.json")
}

/// The validated plan as the window shows it for approval.
pub fn plan_file(qp: &QueuePaths, job: &str) -> PathBuf {
    job_dir(qp, job).join("plan.json")
}

pub fn approval_file(qp: &QueuePaths, job: &str) -> PathBuf {
    job_dir(qp, job).join("approval.json")
}

/// The job's orchestration state; None when it has none (not started, or not an orchestrator job).
pub fn read_state(qp: &QueuePaths, job: &str) -> Option<OrchestraState> {
    let text = std::fs::read_to_string(state_file(qp, job)).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

pub fn read_plan(qp: &QueuePaths, job: &str) -> Option<Plan> {
    let text = std::fs::read_to_string(plan_file(qp, job)).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

/// The state with its file: every change goes through [`Store::update`].
pub struct Store {
    qp: QueuePaths,
    state: Mutex<OrchestraState>,
}

impl Store {
    pub fn new(qp: QueuePaths, state: OrchestraState) -> Store {
        let s = Store { qp, state: Mutex::new(state) };
        s.update(|_| {});
        s
    }

    pub fn update<R>(&self, f: impl FnOnce(&mut OrchestraState) -> R) -> R {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let r = f(&mut g);
        g.version = 1;
        g.updated = Some(crate::manifest::now_string());
        // the window may be reading the file at this moment (Windows refuses the rename then): the next change writes it again
        let _ = crate::agents::write_json_atomic(&state_file(&self.qp, &g.job_id), &*g);
        r
    }

    pub fn get(&self) -> OrchestraState {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Changes one task (and writes the file).
    pub fn task(&self, id: &str, f: impl FnOnce(&mut TaskState)) {
        self.update(|s| {
            if let Some(t) = s.tasks.iter_mut().find(|t| t.id == id) {
                f(t);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_writes_and_state_reads_back() {
        let tmp = tempfile::tempdir().unwrap();
        let qp = QueuePaths::new(tmp.path().join("q"));
        qp.init().unwrap();
        let st = Store::new(qp.clone(), OrchestraState { job_id: "j".into(), title: "T".into(), ..Default::default() });
        st.update(|s| s.tasks.push(TaskState { id: "a".into(), ..Default::default() }));
        st.task("a", |t| t.status = TaskStatus::Running);
        let r = read_state(&qp, "j").unwrap();
        assert_eq!((r.version, r.tasks[0].status), (1, TaskStatus::Running));
        assert!(r.updated.is_some() && read_state(&qp, "nope").is_none());
    }
}
