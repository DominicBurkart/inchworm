use std::path::Path;
use std::time::Duration;

use thiserror::Error;

use crate::exec::{CmdSpec, Runner};

const FETCH_TIMEOUT: Duration = Duration::from_secs(300);
const BRANCH_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Error)]
pub enum BranchError {
    #[error("`{0}` is not a usable base branch name")]
    InvalidBase(String),
    #[error("`{0}` is not a usable attempt branch name")]
    InvalidBranch(String),
    #[error("`{command}` failed: {detail}")]
    Command { command: String, detail: String },
}

fn ref_name_ok(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.starts_with('/')
        && !name.ends_with('/')
        && !name.ends_with('.')
        && !name.ends_with(".lock")
        && !name.contains("..")
        && !name.contains("//")
        && !name.contains("@{")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-'))
}

fn git(repo: &Path, args: &[&str], timeout: Duration) -> CmdSpec {
    let mut full: Vec<String> = [
        "-u",
        "GIT_DIR",
        "-u",
        "GIT_WORK_TREE",
        "-u",
        "GIT_INDEX_FILE",
        "-u",
        "GIT_PREFIX",
        "git",
        "-C",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    full.push(repo.to_string_lossy().into_owned());
    full.extend(["-c", "core.hooksPath=/dev/null"].map(String::from));
    full.extend(args.iter().map(|s| s.to_string()));
    CmdSpec::new("env", full)
        .with_timeout(timeout)
        .in_own_process_group()
}

fn run_git(runner: &dyn Runner, spec: CmdSpec) -> Result<String, BranchError> {
    let command = spec.display();
    let output = runner.run(&spec).map_err(|err| BranchError::Command {
        command: command.clone(),
        detail: err.to_string(),
    })?;
    if !output.success() {
        return Err(BranchError::Command {
            command,
            detail: output.stderr.trim().to_string(),
        });
    }
    Ok(output.stdout)
}

/// ```
/// use inchworm::branch::create_attempt_branch;
/// use inchworm::exec::SystemRunner;
///
/// let missing = std::path::Path::new("/nonexistent/inchworm-doc-test");
/// assert!(create_attempt_branch(&SystemRunner, missing, "main", "not-an-attempt").is_err());
/// ```
pub fn create_attempt_branch(
    runner: &dyn Runner,
    repo: &Path,
    base: &str,
    branch: &str,
) -> Result<(), BranchError> {
    if !ref_name_ok(base) {
        return Err(BranchError::InvalidBase(base.to_string()));
    }
    if !ref_name_ok(branch) || !branch.starts_with("inchworm/") {
        return Err(BranchError::InvalidBranch(branch.to_string()));
    }
    let tracking = format!("refs/remotes/origin/{base}");
    let refspec = format!("+refs/heads/{base}:{tracking}");
    let steps = [
        git(
            repo,
            &["fetch", "--no-tags", "--quiet", "origin", &refspec],
            FETCH_TIMEOUT,
        ),
        git(
            repo,
            &["branch", "--force", branch, &tracking],
            BRANCH_TIMEOUT,
        ),
    ];
    for spec in steps {
        run_git(runner, spec)?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchState {
    pub head: String,
    pub files: Vec<String>,
}

/// ```
/// use inchworm::branch::read_branch_state;
/// use inchworm::exec::SystemRunner;
///
/// let missing = std::path::Path::new("/nonexistent/inchworm-doc-test");
/// assert!(read_branch_state(&SystemRunner, missing, "main", "inchworm/1-a1").is_err());
/// ```
pub fn read_branch_state(
    runner: &dyn Runner,
    repo: &Path,
    base: &str,
    branch: &str,
) -> Result<BranchState, BranchError> {
    if !ref_name_ok(base) {
        return Err(BranchError::InvalidBase(base.to_string()));
    }
    if !ref_name_ok(branch) || !branch.starts_with("inchworm/") {
        return Err(BranchError::InvalidBranch(branch.to_string()));
    }
    let tip = format!("refs/heads/{branch}");
    let range = format!("refs/remotes/origin/{base}...{tip}");
    let head = run_git(
        runner,
        git(repo, &["rev-parse", "--verify", &tip], BRANCH_TIMEOUT),
    )?;
    let names = run_git(
        runner,
        git(
            repo,
            &["diff", "--name-only", "--no-renames", "-z", &range],
            BRANCH_TIMEOUT,
        ),
    )?;
    Ok(BranchState {
        head: head.trim().to_string(),
        files: names
            .split('\0')
            .filter(|name| !name.is_empty())
            .map(String::from)
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::SystemRunner;
    use crate::exec::testing::ScriptedRunner;

    fn repo() -> &'static Path {
        Path::new("/work/repo")
    }

    #[test]
    fn it_fetches_the_base_then_forces_the_branch_onto_it() {
        let runner = ScriptedRunner::new(vec![ScriptedRunner::ok(""), ScriptedRunner::ok("")]);
        create_attempt_branch(&runner, repo(), "main", "inchworm/5-a1").unwrap();
        assert_eq!(
            runner.calls(),
            [
                "env -u GIT_DIR -u GIT_WORK_TREE -u GIT_INDEX_FILE -u GIT_PREFIX git -C /work/repo -c core.hooksPath=/dev/null fetch --no-tags --quiet origin +refs/heads/main:refs/remotes/origin/main",
                "env -u GIT_DIR -u GIT_WORK_TREE -u GIT_INDEX_FILE -u GIT_PREFIX git -C /work/repo -c core.hooksPath=/dev/null branch --force inchworm/5-a1 refs/remotes/origin/main",
            ]
        );
    }

    #[test]
    fn a_base_with_a_slash_is_kept_whole() {
        let runner = ScriptedRunner::new(vec![ScriptedRunner::ok(""), ScriptedRunner::ok("")]);
        create_attempt_branch(&runner, repo(), "release/1.2", "inchworm/5-a1").unwrap();
        assert!(runner.calls()[1].ends_with("refs/remotes/origin/release/1.2"));
    }

    #[test]
    fn unusable_names_are_refused_before_anything_runs() {
        for base in [
            "", "-x", "a b", "a..b", "a@{1}", "/a", "a/", "a//b", "x.lock", "a;b", "a\nb",
        ] {
            let runner = ScriptedRunner::new(vec![]);
            let err = create_attempt_branch(&runner, repo(), base, "inchworm/5-a1").unwrap_err();
            assert!(
                matches!(err, BranchError::InvalidBase(_)),
                "{base:?}: {err}"
            );
            assert!(runner.calls().is_empty(), "{base:?}");
        }
        for branch in [
            "main",
            "inchworm/",
            "-inchworm/5",
            "inchworm/5 a1",
            "other/5-a1",
        ] {
            let runner = ScriptedRunner::new(vec![]);
            let err = create_attempt_branch(&runner, repo(), "main", branch).unwrap_err();
            assert!(
                matches!(err, BranchError::InvalidBranch(_)),
                "{branch:?}: {err}"
            );
            assert!(runner.calls().is_empty(), "{branch:?}");
        }
    }

    #[test]
    fn a_failed_fetch_stops_before_the_branch_is_touched() {
        let runner = ScriptedRunner::new(vec![ScriptedRunner::fail("fatal: could not read\n")]);
        let err = create_attempt_branch(&runner, repo(), "main", "inchworm/5-a1").unwrap_err();
        assert!(
            matches!(&err, BranchError::Command { detail, .. } if detail == "fatal: could not read"),
            "{err}"
        );
        assert!(err.to_string().contains("fetch"));
        assert_eq!(runner.calls().len(), 1);
    }

    #[test]
    fn a_failed_branch_command_is_reported_with_its_stderr() {
        let runner = ScriptedRunner::new(vec![
            ScriptedRunner::ok(""),
            ScriptedRunner::fail("fatal: cannot force update the branch used by worktree\n"),
        ]);
        let err = create_attempt_branch(&runner, repo(), "main", "inchworm/5-a1").unwrap_err();
        assert!(err.to_string().contains("used by worktree"), "{err}");
    }

    #[test]
    fn a_runner_that_cannot_start_is_an_error() {
        let runner = ScriptedRunner::new(vec![Err(std::io::Error::other("no env"))]);
        let err = create_attempt_branch(&runner, repo(), "main", "inchworm/5-a1").unwrap_err();
        assert!(err.to_string().contains("no env"), "{err}");
    }

    fn run(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
            ])
            .args(args)
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_PREFIX")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    #[test]
    fn with_real_git_the_branch_starts_at_the_fetched_base_and_is_reset_on_reuse() {
        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin");
        let clone = dir.path().join("clone");
        std::fs::create_dir_all(&origin).unwrap();
        run(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join("a.txt"), "one").unwrap();
        run(&origin, &["add", "."]);
        run(&origin, &["commit", "-q", "-m", "one"]);
        run(
            dir.path(),
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        std::fs::write(origin.join("a.txt"), "two").unwrap();
        run(&origin, &["commit", "-q", "-am", "two"]);
        let upstream = run(&origin, &["rev-parse", "main"]);
        assert_ne!(run(&clone, &["rev-parse", "main"]), upstream);

        create_attempt_branch(&SystemRunner, &clone, "main", "inchworm/5-a1").unwrap();
        assert_eq!(run(&clone, &["rev-parse", "inchworm/5-a1"]), upstream);
        assert_ne!(run(&clone, &["rev-parse", "main"]), upstream);

        std::fs::write(origin.join("a.txt"), "three").unwrap();
        run(&origin, &["commit", "-q", "-am", "three"]);
        let newer = run(&origin, &["rev-parse", "main"]);
        create_attempt_branch(&SystemRunner, &clone, "main", "inchworm/5-a1").unwrap();
        assert_eq!(run(&clone, &["rev-parse", "inchworm/5-a1"]), newer);
    }

    #[test]
    fn with_real_git_a_missing_remote_branch_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin");
        let clone = dir.path().join("clone");
        std::fs::create_dir_all(&origin).unwrap();
        run(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join("a.txt"), "one").unwrap();
        run(&origin, &["add", "."]);
        run(&origin, &["commit", "-q", "-m", "one"]);
        run(
            dir.path(),
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        let err =
            create_attempt_branch(&SystemRunner, &clone, "nope", "inchworm/5-a1").unwrap_err();
        assert!(matches!(err, BranchError::Command { .. }), "{err}");
    }

    #[test]
    fn branch_state_is_the_tip_and_the_files_changed_since_the_base() {
        let runner = ScriptedRunner::new(vec![
            ScriptedRunner::ok("abc123\n"),
            ScriptedRunner::ok("src/a.rs\0dir/with space.rs\0"),
        ]);
        let state = read_branch_state(&runner, repo(), "main", "inchworm/5-a1").unwrap();
        assert_eq!(state.head, "abc123");
        assert_eq!(state.files, ["src/a.rs", "dir/with space.rs"]);
        let calls = runner.calls();
        assert!(calls[0].ends_with("rev-parse --verify refs/heads/inchworm/5-a1"));
        assert!(calls[1].ends_with(
            "diff --name-only --no-renames -z refs/remotes/origin/main...refs/heads/inchworm/5-a1"
        ));
    }

    #[test]
    fn branch_state_refuses_unusable_names_and_reports_git_failures() {
        let runner = ScriptedRunner::new(vec![]);
        let err = read_branch_state(&runner, repo(), "a..b", "inchworm/5-a1").unwrap_err();
        assert!(matches!(err, BranchError::InvalidBase(_)), "{err}");
        let err = read_branch_state(&runner, repo(), "main", "main").unwrap_err();
        assert!(matches!(err, BranchError::InvalidBranch(_)), "{err}");
        assert!(runner.calls().is_empty());

        let runner = ScriptedRunner::new(vec![ScriptedRunner::fail("fatal: bad revision\n")]);
        let err = read_branch_state(&runner, repo(), "main", "inchworm/5-a1").unwrap_err();
        assert!(err.to_string().contains("bad revision"), "{err}");

        let runner = ScriptedRunner::new(vec![
            ScriptedRunner::ok("abc\n"),
            ScriptedRunner::fail("fatal: no merge base\n"),
        ]);
        let err = read_branch_state(&runner, repo(), "main", "inchworm/5-a1").unwrap_err();
        assert!(err.to_string().contains("no merge base"), "{err}");
    }

    #[test]
    fn with_real_git_a_commit_moves_the_tip_and_lists_its_files() {
        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin");
        let clone = dir.path().join("clone");
        std::fs::create_dir_all(&origin).unwrap();
        run(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join("a.txt"), "one").unwrap();
        run(&origin, &["add", "."]);
        run(&origin, &["commit", "-q", "-m", "one"]);
        run(
            dir.path(),
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        create_attempt_branch(&SystemRunner, &clone, "main", "inchworm/5-a1").unwrap();
        let before = read_branch_state(&SystemRunner, &clone, "main", "inchworm/5-a1").unwrap();
        assert!(before.files.is_empty());

        run(&clone, &["switch", "-q", "inchworm/5-a1"]);
        run(&clone, &["mv", "a.txt", "b.txt"]);
        run(&clone, &["commit", "-q", "-m", "two"]);
        let after = read_branch_state(&SystemRunner, &clone, "main", "inchworm/5-a1").unwrap();
        assert_ne!(after.head, before.head);
        assert_eq!(after.files, ["a.txt", "b.txt"]);
    }
}
