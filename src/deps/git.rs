//! Git sources: resolving a `rev` to a commit, pinning it in `project.lock`
//! and checking it out under `build/deps/<name>/source` (spec 10.2).

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{
    config::{ConfigError, Diagnostics},
    deps::lockfile::{LockEntry, Lockfile},
    executor::path_arg,
    interrupt::Interrupt,
    run_log::run_dir_stamp,
};

/// Where the checkout of dependency `name` lives, relative to the project root.
pub const DEPS_DIR: &str = "build/deps";

/// The deterministic checkout directory of a git dependency.
pub fn source_dir(root: &Path, name: &str) -> PathBuf {
    root.join(DEPS_DIR).join(name).join("source")
}

/// The `GIT_SSH_COMMAND` that keeps ssh from asking anything (a host-key or
/// passphrase prompt reads the terminal, which `GIT_TERMINAL_PROMPT=0` does
/// not cover), or `None` when the user chose their own ssh.
fn default_ssh_command(is_set: impl Fn(&str) -> bool) -> Option<&'static str> {
    (!is_set("GIT_SSH_COMMAND") && !is_set("GIT_SSH")).then_some("ssh -o BatchMode=yes")
}

#[cfg(test)]
thread_local! {
    /// The arguments of each `git` this thread started, for the tests.
    static STARTED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Runs `git <args>` in `cwd` and returns its stdout. A failure carries the
/// command line and git's stderr.
fn git(args: &[&str], cwd: &Path, interrupt: &Interrupt) -> Result<String, String> {
    git_with(args, cwd, &[], interrupt)
}

fn git_with(
    args: &[&str],
    cwd: &Path,
    env: &[(&str, String)],
    interrupt: &Interrupt,
) -> Result<String, String> {
    git_raw(args, cwd, env, interrupt).map(|out| out.trim().to_string())
}

/// Like [`git_with`], and the output is as git wrote it.
fn git_raw(
    args: &[&str],
    cwd: &Path,
    env: &[(&str, String)],
    interrupt: &Interrupt,
) -> Result<String, String> {
    git_bytes(args, cwd, env, interrupt).map(|out| String::from_utf8_lossy(&out).into_owned())
}

/// Like [`git_raw`], without turning the output into text. No git starts once
/// `interrupt` is set, and one that ends then is an error however it ended.
fn git_bytes(
    args: &[&str],
    cwd: &Path,
    env: &[(&str, String)],
    interrupt: &Interrupt,
) -> Result<Vec<u8>, String> {
    let interrupted = || Err(format!("git {} was interrupted", args.join(" ")));
    if interrupt.is_set() {
        return interrupted();
    }
    #[cfg(test)]
    STARTED.with_borrow_mut(|started| started.push(args.join(" ")));
    let mut command = Command::new("git");
    command
        .args(["-c", "advice.detachedHead=false"])
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .envs(env.iter().map(|(k, v)| (*k, v)))
        .stdin(Stdio::null());
    if let Some(ssh) = default_ssh_command(|name| std::env::var_os(name).is_some()) {
        command.env("GIT_SSH_COMMAND", ssh);
    }
    let out = command
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    // git can report the Ctrl-C before forge's handler has run.
    interrupt.note_exit(out.status);
    if interrupt.is_set() {
        return interrupted();
    }
    if out.status.success() {
        return Ok(out.stdout);
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    Err(format!("git {} failed: {}", args.join(" "), stderr.trim()))
}

fn is_hex(s: &str, lengths: std::ops::RangeInclusive<usize>) -> bool {
    lengths.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `url` as git should be given it. A relative path (`./repo`, `../repo`)
/// means a directory next to the manifest like a `path` dependency (spec
/// 10.2), whichever directory git runs in; anything else is passed on as it is.
fn locate(root: &Path, url: &str) -> String {
    if url == "." || url == ".." || url.starts_with("./") || url.starts_with("../") {
        path_arg(&root.join(url))
    } else {
        url.to_string()
    }
}

/// The commit `rev` names in the repository at `url`. A 40-digit hash is
/// returned as it is, without asking the network. Otherwise a tag (the commit
/// an annotated tag points at), a branch or any other ref is looked up with
/// `git ls-remote`, and a 7 to 39 digit abbreviation is expanded in the
/// dependency's own checkout directory (cloned here, so `checkout` reuses it).
pub fn resolve_rev(
    root: &Path,
    name: &str,
    url: &str,
    rev: &str,
    interrupt: &Interrupt,
) -> Result<String, String> {
    if is_hex(rev, 40..=40) {
        return Ok(rev.to_string());
    }
    let located = locate(root, url);
    let url = located.as_str();
    let tag = format!("refs/tags/{rev}");
    let peeled = format!("{tag}^{{}}");
    let head = format!("refs/heads/{rev}");
    let listing = git(
        &["ls-remote", url, &tag, &peeled, &head, rev],
        Path::new("."),
        interrupt,
    )
    .map_err(|e| format!("cannot look up `{rev}` in {url}: {e}"))?;

    let refs: Vec<(&str, &str)> = listing
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .collect();
    // Best first: the commit under an annotated tag, a tag, a branch, then
    // any ref with exactly this name (`HEAD`).
    for wanted in [peeled.as_str(), tag.as_str(), head.as_str(), rev] {
        if let Some((sha, _)) = refs.iter().find(|(_, name)| *name == wanted) {
            return Ok((*sha).to_string());
        }
    }

    if is_hex(rev, 7..=39) {
        return expand_abbreviation(root, name, url, rev, interrupt);
    }
    Err(format!(
        "cannot resolve `{rev}` in {url}: no tag, branch or commit with that name"
    ))
}

/// Expands an abbreviated hash. Only a clone knows the objects, so this clones
/// into the dependency's checkout directory, where `checkout` finds it next.
fn expand_abbreviation(
    root: &Path,
    name: &str,
    url: &str,
    rev: &str,
    interrupt: &Interrupt,
) -> Result<String, String> {
    // `url` is already located.
    let dir = source_dir(root, name);
    ensure_clone(&dir, url, interrupt)?;
    git(
        &["rev-parse", &format!("{rev}^{{commit}}")],
        &dir,
        interrupt,
    )
    .map_err(|e| format!("cannot resolve `{rev}` in {url}: {e}"))
}

/// The file beside the checkout `dir` that is there while git writes the files
/// of `dir`. A stopped clone or checkout can leave `HEAD` naming a commit
/// whose files are not all there, which looking at the directory does not
/// show; a mark that is still there does.
fn unfinished_marker(dir: &Path) -> PathBuf {
    dir.with_extension("unfinished")
}

/// The file beside the checkout `dir` that says its files can be trusted:
/// forge wrote them to the end, or checked them once.
fn verified_marker(dir: &Path) -> PathBuf {
    dir.with_extension("verified")
}

fn mark(marker: &Path) -> Result<(), String> {
    std::fs::write(marker, "").map_err(|e| format!("cannot create {}: {e}", path_arg(marker)))
}

/// Runs `step`, which writes files of the checkout `dir`, with the unfinished
/// mark made. It stays unless `step` succeeds, which marks the checkout as
/// verified instead.
fn writing<T>(
    dir: &Path,
    interrupt: &Interrupt,
    step: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    // A step that will not start must not condemn a good checkout.
    if interrupt.is_set() {
        return Err("interrupted".to_string());
    }
    let marker = unfinished_marker(dir);
    mark(&marker)?;
    let value = step()?;
    mark(&verified_marker(dir))?;
    remove(&marker)?;
    Ok(value)
}

/// Removes a checkout that git did not finish writing, so that it is cloned
/// again.
fn discard_unfinished(dir: &Path) -> Result<(), String> {
    let marker = unfinished_marker(dir);
    if !marker.exists() {
        return Ok(());
    }
    remove(dir)?;
    remove(&marker)
}

/// forge 0.3.0 marked no checkout, so one with neither mark can be one that a
/// stopped clone or checkout left half written, which its `HEAD` alone does not
/// show. Such a checkout is looked at once. With nothing changed it is good: it
/// is marked if it is at `commit`, and otherwise left to be checked out like
/// any other, which marks it. With changes in it, which may be edits made by
/// hand, it is not removed but moved aside, to be cloned again: the warning
/// that says so is returned.
fn verify_unmarked(
    root: &Path,
    name: &str,
    commit: &str,
    interrupt: &Interrupt,
) -> Result<Option<String>, String> {
    let dir = source_dir(root, name);
    if !dir.exists() || verified_marker(&dir).exists() {
        return Ok(None);
    }
    // Without a git to ask, nothing says that the checkout is unsound.
    git(&["--version"], root, interrupt)?;
    let ceiling = ceiling(&dir);
    let run = |args: &[&str]| git_with(args, &dir, &ceiling, interrupt);
    // Untracked files count whatever `status.showUntrackedFiles` says.
    let status = [
        "status",
        "--porcelain",
        "--untracked-files=normal",
        "--ignore-submodules=none",
    ];
    // The commit of a checkout with nothing changed, or why it is moved aside.
    let unreadable = "git cannot read it";
    let clean_head = match dir
        .join(".git")
        .exists()
        .then(|| (run(&["rev-parse", "HEAD"]), run(&status)))
    {
        Some((Ok(head), Ok(changes))) if changes.is_empty() => Ok(head),
        Some((Ok(_), Ok(_))) => Err("it has uncommitted changes"),
        _ => Err(unreadable),
    };
    // A git that was stopped says nothing about the checkout.
    if interrupt.is_set() {
        return Err(format!("interrupted before checking {}", path_arg(&dir)));
    }
    let why = match clean_head {
        Ok(head) => {
            if head.eq_ignore_ascii_case(commit) {
                mark(&verified_marker(&dir))?;
            }
            return Ok(None);
        }
        Err(why) => why,
    };
    let deps = root.join(DEPS_DIR);
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let stamp = run_dir_stamp(now.map_or(0, |since| since.as_secs()));
    let backup = backup_name(&deps, name, &stamp);
    std::fs::rename(&dir, deps.join(&backup)).map_err(|e| {
        format!(
            "cannot move {} to {}: {e}",
            path_arg(&dir),
            path_arg(&deps.join(&backup))
        )
    })?;
    Ok(Some(format!(
        "dependency `{name}`: moved its checkout to {DEPS_DIR}/{backup}, because {why}; cloning again"
    )))
}

/// The name in `deps` for a checkout of `name` that is moved aside at `stamp`,
/// one that nothing has yet.
fn backup_name(deps: &Path, name: &str, stamp: &str) -> String {
    let base = format!("{name}.old-{stamp}");
    std::iter::once(base.clone())
        .chain((1..).map(|n| format!("{base}-{n}")))
        .find(|candidate| deps.join(candidate).symlink_metadata().is_err())
        .expect("some number is free")
}

/// Removes the file or directory at `path`, if there is one.
fn remove(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    let removed = if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    removed.map_err(|e| format!("cannot remove {}: {e}", path_arg(path)))
}

/// Makes `dir` a git work tree whose `origin` is `url`: keeps a valid one,
/// replaces anything else (an interrupted clone leaves a directory that git
/// refuses to clone into).
fn ensure_clone(dir: &Path, url: &str, interrupt: &Interrupt) -> Result<(), String> {
    discard_unfinished(dir)?;
    if is_work_tree(dir, interrupt) {
        return git(&["remote", "set-url", "origin", url], dir, interrupt).map(drop);
    }
    // A git that Ctrl-C stopped cannot say that this is no checkout, so it
    // must not be removed.
    if interrupt.is_set() {
        return Err(format!("interrupted before cloning {url}"));
    }
    remove(dir)?;
    let parent = dir.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("cannot create {}: {e}", path_arg(parent)))?;
    let clone = ["clone", "--quiet", url, &path_arg(dir)];
    writing(dir, interrupt, || git(&clone, parent, interrupt))
        .map(drop)
        .map_err(|e| format!("cannot clone {url}: {e}"))
}

/// Git looks for a repository in the parent directories when `.git` is
/// unusable, which would find the project's own repository. The parent of
/// `dir` is a ceiling it may not enter.
fn ceiling(dir: &Path) -> Vec<(&'static str, String)> {
    dir.parent()
        .map(|parent| vec![("GIT_CEILING_DIRECTORIES", path_arg(parent))])
        .unwrap_or_default()
}

fn is_work_tree(dir: &Path, interrupt: &Interrupt) -> bool {
    let args = ["rev-parse", "--is-inside-work-tree"];
    dir.join(".git").exists()
        && git_with(&args, dir, &ceiling(dir), interrupt).is_ok_and(|out| out == "true")
}

/// A hash of the state of the work tree at `dir`: what `git status` lists as
/// modified, deleted, added or untracked (ignored files are not), the content
/// of the tracked changes (`git diff HEAD`) and the path and content of every
/// untracked file. A checkout that is as it was cloned, and checked out at its
/// commit, gives the same hash and costs one `git status`. An untracked file
/// that cannot be read is an error.
pub fn work_tree_state(dir: &Path, interrupt: &Interrupt) -> Result<String, String> {
    let ceiling = ceiling(dir);
    let status = git_bytes(
        &["status", "--porcelain", "--untracked-files=all", "-z"],
        dir,
        &ceiling,
        interrupt,
    )?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(&status);
    if status.is_empty() {
        return Ok(hasher.finalize().to_hex().to_string());
    }
    let diff = ["diff", "HEAD", "--binary"];
    hasher.update(&git_bytes(&diff, dir, &ceiling, interrupt)?);
    let untracked = git_bytes(
        &["ls-files", "--others", "--exclude-standard", "-z"],
        dir,
        &ceiling,
        interrupt,
    )?;
    for name in untracked.split(|&b| b == 0).filter(|n| !n.is_empty()) {
        let relative = String::from_utf8_lossy(name);
        let path = dir.join(relative.as_ref());
        let unreadable = |e: std::io::Error| format!("cannot read {}: {e}", path_arg(&path));
        hasher.update(name);
        hasher.update(&[0]);
        let meta = std::fs::symlink_metadata(&path).map_err(unreadable)?;
        if meta.is_dir() {
            // A repository inside the checkout: git lists it, not its files.
            continue;
        }
        if meta.file_type().is_symlink() {
            let target = std::fs::read_link(&path).map_err(unreadable)?;
            hasher.update(target.to_string_lossy().as_bytes());
        } else {
            let file = std::fs::File::open(&path).map_err(unreadable)?;
            let mut content = blake3::Hasher::new();
            content.update_reader(file).map_err(unreadable)?;
            hasher.update(content.finalize().as_bytes());
        }
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// Whether `dir` is a work tree of `url` that is already at `commit`.
fn is_at(dir: &Path, url: &str, commit: &str, interrupt: &Interrupt) -> bool {
    // The configured value: `remote get-url` applies `url.*.insteadOf`.
    let origin = ["config", "--get", "remote.origin.url"];
    is_work_tree(dir, interrupt)
        && git(&["rev-parse", "HEAD"], dir, interrupt).is_ok_and(|head| head == commit)
        && git(&origin, dir, interrupt).is_ok_and(|origin| origin == url)
}

/// The commit a checkout is at.
pub fn head_commit(dir: &Path, interrupt: &Interrupt) -> Result<String, String> {
    git(&["rev-parse", "HEAD"], dir, interrupt)
}

/// Whether the work tree at `dir` has no submodule to fetch: it declares none,
/// or each one is initialised and at the commit the work tree records.
fn submodules_current(dir: &Path, interrupt: &Interrupt) -> bool {
    if !dir.join(".gitmodules").is_file() {
        return true;
    }
    // A leading `-` is a submodule that is not initialised, `+` one at another
    // commit and `U` one with merge conflicts.
    git(&["submodule", "status", "--recursive"], dir, interrupt)
        .is_ok_and(|status| !status.lines().any(|line| line.starts_with(['-', '+', 'U'])))
}

/// Fetches the submodules of the work tree at `dir`, at the commits it
/// records. Not shallow: such a commit need not be the tip of a branch.
fn update_submodules(name: &str, dir: &Path, interrupt: &Interrupt) -> Result<(), String> {
    if submodules_current(dir, interrupt) {
        return Ok(());
    }
    let fetch = || {
        git(&["submodule", "sync", "--recursive"], dir, interrupt)?;
        let update = ["submodule", "update", "--init", "--recursive"];
        git(&update, dir, interrupt)
    };
    writing(dir, interrupt, fetch)
        .map(drop)
        .map_err(|e| format!("cannot fetch the submodules of dependency `{name}`: {e}"))
}

/// Checks out `commit` of `url` into `build/deps/<name>/source` and returns
/// that directory, submodules included. A checkout that is already at
/// `commit`, submodules and all, is left alone and nothing is fetched, so a
/// locked build works offline. A checkout that forge 0.3.0 left with changes
/// in it is moved aside first, with a warning on stderr.
pub fn checkout(
    root: &Path,
    name: &str,
    url: &str,
    commit: &str,
    interrupt: &Interrupt,
) -> Result<PathBuf, String> {
    let located = locate(root, url);
    let url = located.as_str();
    let dir = source_dir(root, name);
    discard_unfinished(&dir)?;
    if let Some(warning) = verify_unmarked(root, name, commit, interrupt)? {
        // Said at once: the clone can fail, which loses the load's diagnostics.
        eprintln!("warning: {warning}");
    }
    if is_at(&dir, url, commit, interrupt) {
        update_submodules(name, &dir, interrupt)?;
        return Ok(dir);
    }
    ensure_clone(&dir, url, interrupt)?;
    let run = |args: &[&str]| git(args, &dir, interrupt);
    let object = format!("{commit}^{{commit}}");
    let has_commit = || run(&["cat-file", "-e", &object]);
    if has_commit().is_err() {
        if run(&["fetch", "origin", commit]).is_err() {
            // Some servers refuse to serve a commit by its hash.
            run(&["fetch", "--tags", "origin"])?;
        }
        // A commit that is not there is found out before a file is written.
        has_commit().map_err(|e| format!("no commit {commit} in {url}: {e}"))?;
    }
    writing(&dir, interrupt, || {
        if run(&["checkout", "--force", commit]).is_err() {
            run(&["fetch", "--tags", "origin"])?;
            run(&["checkout", "--force", commit])?;
        }
        Ok(())
    })?;
    update_submodules(name, &dir, interrupt)?;
    Ok(dir)
}

/// The commit for dependency `name`. A lock entry for this `git` and `rev` is
/// used as it is (no network). Otherwise, or with `force`, `rev` is resolved,
/// the entry is replaced and an info line says so.
#[allow(clippy::too_many_arguments)]
pub fn pin(
    lock: &mut Lockfile,
    root: &Path,
    name: &str,
    url: &str,
    rev: &str,
    force: bool,
    diags: &mut Diagnostics,
    interrupt: &Interrupt,
) -> Result<String, ConfigError> {
    if !force
        && let Some(entry) = lock.entries.get(name)
        && entry.git == url
        && entry.rev == rev
    {
        return Ok(entry.commit.clone());
    }
    let commit = resolve_rev(root, name, url, rev, interrupt)
        .map_err(|message| ConfigError::at_key(format!("dependency.{name}"), "rev", message))?;
    let short = &commit[..commit.len().min(12)];
    diags.info(format!("pinned {name} {rev} -> {short}"));
    lock.entries.insert(
        name.to_string(),
        LockEntry {
            git: url.to_string(),
            rev: rev.to_string(),
            commit: commit.clone(),
        },
    );
    Ok(commit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn have_git() -> bool {
        Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    #[test]
    fn a_relative_url_is_taken_from_the_manifest_directory() {
        let root = Path::new("/work/app");
        assert_eq!(locate(root, "../lib"), path_arg(&root.join("../lib")));
        assert_eq!(locate(root, "./lib"), path_arg(&root.join("./lib")));
        for url in [
            "https://example.com/x.git",
            "git@example.com:x/y.git",
            "/abs/repo",
            "file:///abs/repo",
            "C:/repos/x",
        ] {
            assert_eq!(locate(root, url), url);
        }
    }

    #[test]
    fn an_interrupted_checkout_runs_nothing_and_removes_nothing() {
        let t = tempfile::tempdir().unwrap();
        let dir = source_dir(t.path(), "dep");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("keep"), "mine").unwrap();
        let interrupt = Interrupt::new();
        interrupt.set();
        // A git that was stopped says nothing about the directory, so it must
        // not be taken for a broken checkout.
        let url = "https://example.com/dep.git";
        checkout(t.path(), "dep", url, &"0".repeat(40), &interrupt).unwrap_err();
        assert!(dir.join("keep").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn a_git_that_sigint_ends_sets_the_flag() {
        // A shell cannot send a signal that this process was started ignoring.
        if !have_git() || crate::interrupt::sigint_is_ignored() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let interrupt = Interrupt::new();
        // the alias's shell kills the git that started it
        let args = ["-c", "alias.cut=!kill -INT $PPID", "cut"];
        git(&args, t.path(), &interrupt).unwrap_err();
        assert!(interrupt.is_set());
    }

    /// A repository in `dir` with two commits of the files `a` and `b`, which
    /// hold `one` and then `two`. Returns the two commits.
    fn two_commits(dir: &Path) -> (String, String) {
        std::fs::create_dir_all(dir).unwrap();
        let run = |args: &[&str]| git(args, dir, &Interrupt::new()).unwrap();
        run(&["init", "-q", "."]);
        run(&["config", "user.email", "forge@example.com"]);
        run(&["config", "user.name", "Forge Test"]);
        run(&["config", "commit.gpgsign", "false"]);
        let commit = |text: &str| {
            std::fs::write(dir.join("a"), text).unwrap();
            std::fs::write(dir.join("b"), text).unwrap();
            run(&["add", "."]);
            run(&["commit", "-q", "-m", text]);
            run(&["rev-parse", "HEAD"])
        };
        (commit("one"), commit("two"))
    }

    fn read(path: PathBuf) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn a_checkout_that_sigint_cut_short_is_made_again() {
        if !have_git() || crate::interrupt::sigint_is_ignored() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let (one, two) = two_commits(&t.path().join("up"));
        let url = path_arg(&t.path().join("up"));
        let quiet = Interrupt::new();
        let dir = checkout(t.path(), "dep", &url, &two, &quiet).unwrap();
        // Writing `b` ends git with `SIGINT`, as a Ctrl-C would.
        let smudge = ["config", "filter.cut.smudge", "kill -INT $PPID; cat"];
        git(&smudge, &dir, &quiet).unwrap();
        std::fs::write(dir.join(".git/info/attributes"), "b filter=cut\n").unwrap();

        let interrupt = Interrupt::new();
        checkout(t.path(), "dep", &url, &one, &interrupt).unwrap_err();
        assert!(interrupt.is_set());
        // `HEAD` still names `two`, but the files are not all of it.
        assert_eq!(head_commit(&dir, &quiet).unwrap(), two);
        assert_eq!(read(dir.join("a")), "one");

        checkout(t.path(), "dep", &url, &two, &quiet).unwrap();
        assert_eq!(
            (read(dir.join("a")), read(dir.join("b"))),
            ("two".into(), "two".into())
        );
    }

    #[test]
    fn a_checkout_left_unfinished_is_cloned_again() {
        if !have_git() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let (_, two) = two_commits(&t.path().join("up"));
        let url = path_arg(&t.path().join("up"));
        let quiet = Interrupt::new();
        let dir = checkout(t.path(), "dep", &url, &two, &quiet).unwrap();
        let marker = dir.with_extension("unfinished");
        assert!(!marker.exists());

        // What an interrupted clone leaves: `HEAD` names the commit, and not
        // all of its files are written.
        std::fs::remove_file(dir.join("b")).unwrap();
        std::fs::write(dir.join("half"), "").unwrap();
        std::fs::write(&marker, "").unwrap();
        checkout(t.path(), "dep", &url, &two, &quiet).unwrap();
        assert_eq!(read(dir.join("b")), "two");
        assert!(!dir.join("half").exists() && !marker.exists());
    }

    #[test]
    fn a_checkout_that_git_could_not_finish_is_not_trusted() {
        if !have_git() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let (one, two) = two_commits(&t.path().join("up"));
        let url = path_arg(&t.path().join("up"));
        let quiet = Interrupt::new();
        let dir = checkout(t.path(), "dep", &url, &one, &quiet).unwrap();
        let marker = dir.with_extension("unfinished");

        // Nothing starts once interrupted, so a good checkout gets no mark.
        let interrupt = Interrupt::new();
        interrupt.set();
        checkout(t.path(), "dep", &url, &two, &interrupt).unwrap_err();
        assert!(!marker.exists());
        // Nor does a commit that is not there.
        checkout(t.path(), "dep", &url, &"0".repeat(40), &quiet).unwrap_err();
        assert!(!marker.exists());

        // A lock that a killed git left stands for whatever stops the writing.
        let lock = dir.join(".git/index.lock");
        std::fs::write(&lock, "").unwrap();
        checkout(t.path(), "dep", &url, &two, &quiet).unwrap_err();
        assert!(marker.exists());
        assert_eq!(head_commit(&dir, &quiet).unwrap(), one);
        checkout(t.path(), "dep", &url, &one, &quiet).unwrap();
        assert!(!lock.exists() && !marker.exists());
    }

    /// A checkout of `dep` at the second of two commits as forge 0.3.0 left
    /// one, with no mark, and a file in `.git` that a new clone would not have.
    /// Returns the URL, the directory and the two commits.
    fn unmarked(root: &Path) -> (String, PathBuf, String, String) {
        let (one, two) = two_commits(&root.join("up"));
        let url = path_arg(&root.join("up"));
        let dir = checkout(root, "dep", &url, &two, &Interrupt::new()).unwrap();
        std::fs::remove_file(dir.with_extension("verified")).unwrap();
        std::fs::write(dir.join(".git/kept"), "").unwrap();
        (url, dir, one, two)
    }

    #[test]
    fn a_checkout_without_a_mark_is_checked_once() {
        if !have_git() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let (url, dir, _, two) = unmarked(t.path());
        let again = || {
            STARTED.take();
            checkout(t.path(), "dep", &url, &two, &Interrupt::new()).unwrap();
            STARTED.take()
        };
        let status = "status --porcelain --untracked-files=normal --ignore-submodules=none";

        let checked = again();
        assert!(checked.iter().any(|args| args == status), "{checked:?}");
        assert!(dir.join(".git/kept").exists(), "cloned again");
        assert!(dir.with_extension("verified").exists());
        // only what tells that the checkout is at the commit
        let marked = again();
        assert_eq!(
            marked,
            [
                "rev-parse --is-inside-work-tree",
                "rev-parse HEAD",
                "config --get remote.origin.url",
            ]
        );
    }

    /// The checkouts of `dep` that were moved aside, by name.
    fn set_aside(root: &Path) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = std::fs::read_dir(root.join(DEPS_DIR))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                let name = path.file_name().unwrap().to_string_lossy();
                name.starts_with("dep.old-")
            })
            .collect();
        found.sort();
        found
    }

    #[test]
    fn a_clean_checkout_without_a_mark_at_another_commit_is_checked_out_in_place() {
        if !have_git() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let (url, dir, one, two) = unmarked(t.path());
        let older = || git(&["reset", "-q", "--hard", &one], &dir, &Interrupt::new()).unwrap();
        older();
        checkout(t.path(), "dep", &url, &two, &Interrupt::new()).unwrap();
        assert!(dir.join(".git/kept").exists(), "cloned again");
        assert_eq!(read(dir.join("b")), "two");
        assert!(dir.with_extension("verified").exists());
        assert_eq!(set_aside(t.path()), Vec::<PathBuf>::new());

        // with an edit, the commit it is at changes nothing
        older();
        std::fs::remove_file(dir.with_extension("verified")).unwrap();
        std::fs::write(dir.join("a"), "mine").unwrap();
        checkout(t.path(), "dep", &url, &two, &Interrupt::new()).unwrap();
        assert_eq!(read(dir.join("a")), "two");
        let found = set_aside(t.path());
        let [backup] = &found[..] else {
            panic!("{found:?}");
        };
        assert_eq!(read(backup.join("a")), "mine");
    }

    #[test]
    fn a_checkout_without_a_mark_with_a_changed_tree_is_set_aside_with_its_edits() {
        if !have_git() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let (url, dir, _, two) = unmarked(t.path());
        // an edit by hand, and what a stopped checkout leaves: a missing file
        std::fs::write(dir.join("a"), "mine").unwrap();
        std::fs::remove_file(dir.join("b")).unwrap();
        checkout(t.path(), "dep", &url, &two, &Interrupt::new()).unwrap();
        assert!(!dir.join(".git/kept").exists());
        assert_eq!(
            (read(dir.join("a")), read(dir.join("b"))),
            ("two".into(), "two".into())
        );
        let first = set_aside(t.path());
        let [backup] = &first[..] else {
            panic!("{first:?}");
        };
        assert_eq!(read(backup.join("a")), "mine");
        assert!(backup.join(".git/kept").exists());

        // a new file counts too, whatever the user's git shows, and no backup
        // takes the place of another
        std::fs::remove_file(dir.with_extension("verified")).unwrap();
        let hide = ["config", "status.showUntrackedFiles", "no"];
        git(&hide, &dir, &Interrupt::new()).unwrap();
        std::fs::write(dir.join("new"), "also mine").unwrap();
        checkout(t.path(), "dep", &url, &two, &Interrupt::new()).unwrap();
        assert!(!dir.join("new").exists());
        let both = set_aside(t.path());
        assert_eq!(both.len(), 2, "{both:?}");
        assert!(both.iter().any(|backup| backup.join("new").exists()));
        assert_eq!(read(backup.join("a")), "mine");
    }

    #[test]
    fn a_backup_takes_a_name_that_nothing_has() {
        let t = tempfile::tempdir().unwrap();
        let next = || backup_name(t.path(), "dep", "20261225T101010Z");
        for expected in ["", "-1", "-2"] {
            let name = next();
            assert_eq!(name, format!("dep.old-20261225T101010Z{expected}"));
            std::fs::create_dir(t.path().join(name)).unwrap();
        }
    }

    #[test]
    fn an_interrupted_check_keeps_the_checkout_and_marks_nothing() {
        if !have_git() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let (url, dir, _, two) = unmarked(t.path());
        let interrupt = Interrupt::new();
        interrupt.set();
        STARTED.take();
        checkout(t.path(), "dep", &url, &two, &interrupt).unwrap_err();
        assert_eq!(STARTED.take(), Vec::<String>::new());
        assert!(dir.join(".git/kept").exists());
        assert!(!dir.with_extension("verified").exists());
    }

    #[test]
    fn a_clone_made_to_expand_a_hash_is_not_made_again() {
        if !have_git() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let (one, _) = two_commits(&t.path().join("up"));
        let url = path_arg(&t.path().join("up"));
        let quiet = Interrupt::new();
        // the clone is at the second commit, not at the one asked for
        let commit = resolve_rev(t.path(), "dep", &url, &one[..12], &quiet).unwrap();
        assert_eq!(commit, one);
        let dir = source_dir(t.path(), "dep");
        std::fs::write(dir.join(".git/kept"), "").unwrap();
        checkout(t.path(), "dep", &url, &commit, &quiet).unwrap();
        assert!(dir.join(".git/kept").exists());
        assert_eq!(read(dir.join("b")), "one");
    }

    #[test]
    fn a_clone_that_did_not_finish_leaves_the_mark() {
        if !have_git() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let dir = source_dir(t.path(), "dep");
        let url = path_arg(&t.path().join("no-such-repository"));
        ensure_clone(&dir, &url, &Interrupt::new()).unwrap_err();
        assert!(dir.with_extension("unfinished").exists());
    }

    #[test]
    fn ssh_never_asks_a_question_unless_the_user_chose_their_ssh() {
        assert_eq!(default_ssh_command(|_| false), Some("ssh -o BatchMode=yes"));
        assert_eq!(default_ssh_command(|n| n == "GIT_SSH_COMMAND"), None);
        assert_eq!(default_ssh_command(|n| n == "GIT_SSH"), None);
    }

    #[test]
    fn insteadof_does_not_hide_a_checkout_that_is_current() {
        if !have_git() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("repo");
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| git(args, &dir, &Interrupt::new()).unwrap();
        run(&["init", "-q", "."]);
        run(&["config", "user.email", "forge@example.com"]);
        run(&["config", "user.name", "Forge Test"]);
        run(&["config", "commit.gpgsign", "false"]);
        run(&["commit", "-q", "--allow-empty", "-m", "one"]);
        let head = run(&["rev-parse", "HEAD"]);
        let url = "https://example.com/dep.git";
        run(&["remote", "add", "origin", url]);
        assert!(is_at(&dir, url, &head, &Interrupt::new()));

        // `get-url` would now answer with the rewritten URL.
        run(&[
            "config",
            "url.ssh://git@example.com/.insteadOf",
            "https://example.com/",
        ]);
        assert_ne!(run(&["remote", "get-url", "origin"]), url);
        assert!(is_at(&dir, url, &head, &Interrupt::new()));
        assert!(!is_at(
            &dir,
            "https://example.com/other.git",
            &head,
            &Interrupt::new()
        ));
    }

    #[test]
    fn the_state_of_a_work_tree_follows_its_edits() {
        if !have_git() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("repo");
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| git(args, &dir, &Interrupt::new()).unwrap();
        run(&["init", "-q", "."]);
        run(&["config", "user.email", "forge@example.com"]);
        run(&["config", "user.name", "Forge Test"]);
        run(&["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("a.c"), "one").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "one"]);

        let clean = work_tree_state(&dir, &Interrupt::new()).unwrap();
        assert_eq!(work_tree_state(&dir, &Interrupt::new()).unwrap(), clean);

        std::fs::write(dir.join("a.c"), "two").unwrap();
        let edited = work_tree_state(&dir, &Interrupt::new()).unwrap();
        assert_ne!(edited, clean);
        std::fs::write(dir.join("a.c"), "one").unwrap();
        assert_eq!(work_tree_state(&dir, &Interrupt::new()).unwrap(), clean);

        // The same file edited again is `M` before and after: its content
        // counts.
        std::fs::write(dir.join("a.c"), "two").unwrap();
        std::fs::write(dir.join("a.c"), "three").unwrap();
        let three = work_tree_state(&dir, &Interrupt::new()).unwrap();
        assert_ne!(three, edited);
        assert_ne!(three, clean);
        std::fs::write(dir.join("a.c"), "two").unwrap();
        assert_eq!(work_tree_state(&dir, &Interrupt::new()).unwrap(), edited);
        std::fs::write(dir.join("a.c"), "one").unwrap();
        assert_eq!(work_tree_state(&dir, &Interrupt::new()).unwrap(), clean);

        // An untracked file: its content counts, and removing it restores the
        // clean state.
        std::fs::write(dir.join("new.c"), "a").unwrap();
        let added = work_tree_state(&dir, &Interrupt::new()).unwrap();
        assert_ne!(added, clean);
        std::fs::write(dir.join("new.c"), "b").unwrap();
        assert_ne!(work_tree_state(&dir, &Interrupt::new()).unwrap(), added);
        std::fs::remove_file(dir.join("new.c")).unwrap();
        assert_eq!(work_tree_state(&dir, &Interrupt::new()).unwrap(), clean);

        std::fs::create_dir(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/new.c"), "").unwrap();
        assert_ne!(
            work_tree_state(&dir, &Interrupt::new()).unwrap(),
            clean,
            "an untracked file"
        );
        std::fs::remove_file(dir.join("sub/new.c")).unwrap();
        std::fs::remove_file(dir.join("a.c")).unwrap();
        assert_ne!(
            work_tree_state(&dir, &Interrupt::new()).unwrap(),
            clean,
            "a deleted file"
        );
    }

    #[test]
    fn the_state_of_what_is_not_a_work_tree_cannot_be_read() {
        if !have_git() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let outer = t.path().join("project");
        let inner = outer.join("build/deps/dep/source");
        std::fs::create_dir_all(&inner).unwrap();
        git(&["init", "-q", "."], &outer, &Interrupt::new()).unwrap();
        // The outer repository's state is not this directory's.
        assert!(work_tree_state(&inner, &Interrupt::new()).is_err());
    }

    #[test]
    fn a_broken_dot_git_does_not_lead_to_the_surrounding_repository() {
        if !have_git() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let outer = t.path().join("project");
        let inner = outer.join("build/deps/dep/source");
        std::fs::create_dir_all(&inner).unwrap();
        git(&["init", "-q", "."], &outer, &Interrupt::new()).unwrap();
        // The outer repository is found from inside, as `git` itself would.
        assert_eq!(
            git(
                &["rev-parse", "--is-inside-work-tree"],
                &inner,
                &Interrupt::new()
            )
            .unwrap(),
            "true"
        );
        // A `.git` that git cannot use.
        std::fs::create_dir(inner.join(".git")).unwrap();
        assert!(!is_work_tree(&inner, &Interrupt::new()));
    }
}
