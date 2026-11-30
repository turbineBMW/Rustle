//! Self-update: is GitHub's `main` ahead of the commit this binary was built
//! from? And the script that pulls `main` and runs `install.sh`.
//!
//! The GTK build script records the commit (`RUSTLE_GIT_SHA`) and the source
//! checkout; [`check`] compares GitHub's `main` against that commit. It never
//! prompts: `gh` and the public API need no passphrase, and `git ls-remote`
//! runs with SSH batch mode and askpass off. Local commits not yet pushed
//! count as up to date. Everything here blocks; run it on a worker thread.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::Duration;

/// Delay after startup before the first check.
pub const FIRST_CHECK: Duration = Duration::from_secs(5);
/// How often to check GitHub for new commits on `main`.
pub const CHECK_EVERY: Duration = Duration::from_secs(30 * 60);

const HOST: &str = "github.com";
const BRANCH: &str = "main";
const DEFAULT_REMOTE: &str = "origin";
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

/// Run by `bash -c UPDATE_SCRIPT rustle-update <repo> <remote>`.
pub const UPDATE_SCRIPT: &str = r#"set -euo pipefail
cd "$1"
remote="$2"
echo "Updating Rustle in $PWD"
branch=$(git symbolic-ref --short HEAD 2>/dev/null || true)
if [ "$branch" != "main" ]; then
  echo "+ git switch main"
  git switch main
fi
echo "+ git pull --ff-only $remote main"
git pull --ff-only "$remote" main
echo "+ sh install.sh"
sh install.sh
"#;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct CheckError(String);

impl CheckError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

type Result<T> = std::result::Result<T, CheckError>;

/// Where the source checkout lives and which commit this binary came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub repo: PathBuf,
    pub built_sha: String,
}

impl Target {
    /// The checkout at `repo` if it still exists with its `.git` and
    /// `install.sh`, and the binary knows which commit it was built from.
    pub fn detect(repo: &Path, built_sha: &str) -> Option<Self> {
        if built_sha.is_empty() || !is_hex_sha(built_sha) {
            return None;
        }
        (repo.join(".git").exists() && repo.join("install.sh").is_file()).then(|| Self {
            repo: repo.to_path_buf(),
            built_sha: built_sha.to_string(),
        })
    }
}

/// Commits on GitHub's `main` that this binary doesn't have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update {
    /// The git remote to pull from (`origin`, or whichever points at GitHub).
    pub remote_name: String,
    /// The commit at the tip of `main`.
    pub remote_sha: String,
    /// How many commits `main` is ahead of the running binary, when known.
    pub ahead_by: Option<usize>,
    /// First line of the newest commit's message, when known.
    pub latest_subject: Option<String>,
}

/// Is `remote`'s `main` ahead of `target.built_sha`?
pub fn check(target: &Target) -> Result<Option<Update>> {
    let gh_remote = github_remote(&target.repo)?;
    let (remote_name, remote_sha, latest_subject, gh_token) = match &gh_remote {
        Some(remote) => fetch_github_main(&target.repo, remote)?,
        None => {
            let sha = ls_remote_main(&target.repo, DEFAULT_REMOTE)?;
            (DEFAULT_REMOTE.to_string(), sha, None, None)
        }
    };

    if remote_sha == target.built_sha || is_ancestor(&target.repo, &remote_sha, &target.built_sha) {
        return Ok(None);
    }
    let ahead_by = local_ahead_count(&target.repo, &target.built_sha, &remote_sha).or_else(|| {
        gh_remote.as_ref().and_then(|remote| {
            github_ahead_count(gh_token.as_deref(), remote, &target.built_sha, &remote_sha)
        })
    });
    Ok(Some(Update {
        remote_name,
        remote_sha,
        ahead_by,
        latest_subject,
    }))
}

/// Strip ANSI CSI/OSC escape sequences so tool output reads cleanly in a
/// text view.
pub fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                for ch in chars.by_ref() {
                    if ('@'..='~').contains(&ch) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                while let Some(ch) = chars.next() {
                    if ch == '\x07' {
                        break;
                    }
                    if ch == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    out
}

/// The binary to start after an update: `~/.local/bin/rustle`, where
/// install.sh puts it, else the running executable's path.
pub fn restart_binary(home: &Path) -> Option<PathBuf> {
    let installed = home.join(".local/bin/rustle");
    if installed.is_file() {
        return Some(installed);
    }
    let exe = std::env::current_exe().ok()?;
    let raw = exe.to_string_lossy();
    // Replaced on disk by the install, /proc/self/exe reads "... (deleted)".
    let cleaned = PathBuf::from(raw.strip_suffix(" (deleted)").unwrap_or(&raw));
    cleaned.is_file().then_some(cleaned)
}

// ---------- GitHub remote detection ----------

#[derive(Clone, Debug, PartialEq, Eq)]
struct Remote {
    name: String,
    host: String,
    owner: String,
    repo: String,
}

impl Remote {
    fn slug(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }
}

/// `main`'s tip (and subject, through the API) without ever prompting: `gh`,
/// then the public REST API, then a non-interactive `git ls-remote`.
#[allow(clippy::type_complexity)]
fn fetch_github_main(
    repo: &Path,
    remote: &Remote,
) -> Result<(String, String, Option<String>, Option<String>)> {
    if let Some((sha, subject, token)) = gh_fetch_main(remote) {
        return Ok((remote.name.clone(), sha, subject, Some(token)));
    }
    if let Ok((sha, subject)) = http_github_main(remote) {
        return Ok((remote.name.clone(), sha, subject, None));
    }
    let sha = ls_remote_main(repo, &remote.name)?;
    Ok((remote.name.clone(), sha, None, None))
}

fn gh_binary() -> PathBuf {
    static FOUND: OnceLock<PathBuf> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
                .map(|p| std::env::split_paths(&p).collect())
                .unwrap_or_default();
            dirs.push(glib::home_dir().join(".local/bin"));
            dirs.into_iter()
                .map(|d| d.join("gh"))
                .find(|p| p.is_file())
                .unwrap_or_else(|| PathBuf::from("gh"))
        })
        .clone()
}

/// Run `gh` quietly. A token, when given, goes in the environment; it is
/// never logged.
fn run_gh(token: Option<&str>, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new(gh_binary());
    cmd.args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_SPINNER_DISABLED", "1")
        .env("NO_COLOR", "1")
        .env("GH_PAGER", "cat")
        .env_remove("GITHUB_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match token {
        Some(token) => cmd.env("GH_TOKEN", token),
        None => cmd.env_remove("GH_TOKEN"),
    };
    let out = cmd
        .output()
        .map_err(|e| CheckError::new(format!("could not run gh: {e}")))?;
    if !out.status.success() {
        return Err(CheckError::new("gh failed"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// gh's signed-in GitHub accounts, the active one first.
fn gh_accounts() -> Result<Vec<String>> {
    let out = run_gh(
        None,
        &["auth", "status", "--hostname", HOST, "--json", "hosts"],
    )?;
    let value: Value =
        serde_json::from_str(&out).map_err(|e| CheckError::new(format!("gh auth status: {e}")))?;
    let mut entries: Vec<(bool, String)> = value["hosts"][HOST]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| a["state"].as_str().is_none_or(|s| s == "success"))
        .filter_map(|a| {
            Some((
                a["active"].as_bool().unwrap_or(false),
                a["login"].as_str()?.to_string(),
            ))
        })
        .collect();
    entries.sort_by_key(|(active, _)| !active);
    Ok(entries.into_iter().map(|(_, login)| login).collect())
}

fn gh_token(login: &str) -> Result<String> {
    let out = run_gh(
        None,
        &["auth", "token", "--hostname", HOST, "--user", login],
    )?;
    let token = out.trim().to_string();
    if token.is_empty() {
        return Err(CheckError::new(format!("gh has no token for {login}")));
    }
    Ok(token)
}

fn gh_api_get(token: &str, path: &str) -> Result<Value> {
    let out = run_gh(
        Some(token),
        &[
            "api",
            "-X",
            "GET",
            path,
            "-H",
            "Accept: application/vnd.github+json",
        ],
    )?;
    serde_json::from_str(&out).map_err(|e| CheckError::new(format!("gh api {path}: {e}")))
}

/// The gh account most likely to see the repo: the one named like its owner,
/// or one named in an SSH host alias (`github_personal`).
fn guess_account(accounts: &[String], remote: &Remote) -> Option<String> {
    let owner = remote.owner.to_lowercase();
    let alias = remote.host.to_lowercase();
    accounts
        .iter()
        .find(|a| a.to_lowercase() == owner)
        .or_else(|| {
            accounts
                .iter()
                .find(|a| alias != HOST && alias.contains(&a.to_lowercase()))
        })
        .cloned()
}

fn gh_fetch_main(remote: &Remote) -> Option<(String, Option<String>, String)> {
    let accounts = gh_accounts().ok()?;
    let guess = guess_account(&accounts, remote);
    let mut order: Vec<&String> = guess.iter().collect();
    order.extend(accounts.iter().filter(|a| Some(*a) != guess.as_ref()));
    for login in order {
        let Ok(token) = gh_token(login) else { continue };
        let path = format!("repos/{}/commits/{BRANCH}", remote.slug());
        if let Some((sha, subject)) = gh_api_get(&token, &path)
            .ok()
            .and_then(|v| parse_commit_head(&v))
        {
            return Some((sha, subject, token));
        }
    }
    None
}

fn http_get_json(url: &str) -> Result<Value> {
    let agent = ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .build(),
        )
        .timeout_global(Some(HTTP_TIMEOUT))
        .build()
        .new_agent();
    let mut response = agent
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", concat!("rustle/", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|e| CheckError::new(format!("GET {url}: {e}")))?;
    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|e| CheckError::new(format!("GET {url}: {e}")))?;
    serde_json::from_str(&body).map_err(|e| CheckError::new(format!("GET {url}: {e}")))
}

fn http_github_main(remote: &Remote) -> Result<(String, Option<String>)> {
    let url = format!(
        "https://api.github.com/repos/{}/commits/{BRANCH}",
        remote.slug()
    );
    parse_commit_head(&http_get_json(&url)?)
        .ok_or_else(|| CheckError::new("unexpected GitHub commits response"))
}

fn github_ahead_count(
    token: Option<&str>,
    remote: &Remote,
    base: &str,
    head: &str,
) -> Option<usize> {
    let path = format!("repos/{}/compare/{base}...{head}", remote.slug());
    if let Some(token) = token {
        if let Ok(value) = gh_api_get(token, &path) {
            return parse_ahead_by(&value);
        }
    }
    parse_ahead_by(&http_get_json(&format!("https://api.github.com/{path}")).ok()?)
}

/// `host`, `owner` and `repo` from a remote URL: `git@host:owner/repo.git`,
/// `host:owner/repo`, `ssh://git@host[:port]/owner/repo.git` or
/// `https://host/owner/repo`.
fn parse_remote_url(url: &str) -> Option<(String, String, String)> {
    let url = url.trim();
    let (host, path) = if let Some((_, rest)) = url.split_once("://") {
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit('@').next()?;
        let host = host.split(':').next()?;
        (host.to_string(), path.to_string())
    } else {
        // scp-like: [user@]host:path
        let (authority, path) = url.split_once(':')?;
        if authority.contains('/') {
            return None;
        }
        (authority.rsplit('@').next()?.to_string(), path.to_string())
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = path.split('/');
    let (owner, repo) = (parts.next()?, parts.next()?);
    if owner.is_empty() || repo.is_empty() || parts.next().is_some() || host.is_empty() {
        return None;
    }
    Some((host, owner.to_string(), repo.to_string()))
}

/// github.com itself, or an SSH alias that ssh resolves to it.
fn is_github_host(host: &str) -> bool {
    let is_github =
        |h: &str| h.eq_ignore_ascii_case(HOST) || h.eq_ignore_ascii_case("ssh.github.com");
    if is_github(host) {
        return true;
    }
    Command::new("ssh")
        .args(["-G", host])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_some_and(|o| {
            String::from_utf8_lossy(&o.stdout).lines().any(|l| {
                l.strip_prefix("hostname ")
                    .is_some_and(|h| is_github(h.trim()))
            })
        })
}

/// The checkout's GitHub remote: `origin` if it's on GitHub, else the first
/// that is.
fn github_remote(root: &Path) -> Result<Option<Remote>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .args(["remote", "-v"])
        .output()
        .map_err(|e| CheckError::new(format!("could not run git: {e}")))?;
    if !out.status.success() {
        return Ok(None);
    }
    let mut remotes: Vec<(String, String)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.ends_with("(fetch)"))
        .filter_map(|l| {
            let mut parts = l.split_whitespace();
            Some((parts.next()?.to_string(), parts.next()?.to_string()))
        })
        .collect();
    remotes.sort_by_key(|(name, _)| name != DEFAULT_REMOTE);
    for (name, url) in remotes {
        if let Some((host, owner, repo)) = parse_remote_url(&url) {
            if is_github_host(&host) {
                return Ok(Some(Remote {
                    name,
                    host,
                    owner,
                    repo,
                }));
            }
        }
    }
    Ok(None)
}

/// `git ls-remote <remote> refs/heads/main` with terminal prompts and
/// `SSH_ASKPASS` off, so a background check never pops up a dialog.
fn ls_remote_main(repo: &Path, remote: &str) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "core.sshCommand=ssh -o BatchMode=yes -o ConnectTimeout=10",
        ])
        .args([
            "ls-remote",
            "--exit-code",
            remote,
            &format!("refs/heads/{BRANCH}"),
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env_remove("SSH_ASKPASS")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| CheckError::new(format!("could not run git ls-remote: {e}")))?;
    if !out.status.success() {
        return Err(CheckError::new(format!("git ls-remote {remote} failed")));
    }
    parse_ls_remote(&String::from_utf8_lossy(&out.stdout))
        .ok_or_else(|| CheckError::new("no main ref in ls-remote output"))
}

fn parse_ls_remote(output: &str) -> Option<String> {
    let sha = output.lines().next()?.split_whitespace().next()?;
    is_hex_sha(sha).then(|| sha.to_string())
}

fn parse_commit_head(value: &Value) -> Option<(String, Option<String>)> {
    let sha = value["sha"].as_str()?;
    if !is_hex_sha(sha) {
        return None;
    }
    let subject = value["commit"]["message"]
        .as_str()
        .and_then(|msg| msg.lines().next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some((sha.to_string(), subject))
}

fn is_hex_sha(s: &str) -> bool {
    s.len() >= 7 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether `ancestor` is reachable from `descendant` in the local object
/// store (false when either is unknown locally).
fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn local_ahead_count(repo: &Path, base: &str, head: &str) -> Option<usize> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-list", "--count", &format!("{base}..{head}")])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|&n| n > 0)
}

fn parse_ahead_by(value: &Value) -> Option<usize> {
    value["ahead_by"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A bare "remote" and a clone of it with one pushed commit.
    fn repo_pair() -> (tempfile::TempDir, PathBuf, PathBuf, String) {
        let root = tempfile::tempdir().unwrap();
        let bare = root.path().join("remote.git");
        let work = root.path().join("local");
        std::fs::create_dir_all(&bare).unwrap();
        git(&bare, &["init", "--bare", "-b", "main"]);
        git(
            root.path(),
            &["clone", bare.to_str().unwrap(), work.to_str().unwrap()],
        );
        // Whatever init.defaultBranch says, the clone of an empty repo is on main.
        git(&work, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        std::fs::write(work.join("README.md"), "v1\n").unwrap();
        git(&work, &["add", "README.md"]);
        git(&work, &["commit", "-m", "initial"]);
        git(&work, &["push", "-u", "origin", "main"]);
        let sha = git(&work, &["rev-parse", "HEAD"]);
        (root, bare, work, sha)
    }

    fn push_remote_commit(root: &Path, bare: &Path, file: &str, msg: &str) -> String {
        let other = root.join(format!("other-{file}"));
        git(
            root,
            &["clone", bare.to_str().unwrap(), other.to_str().unwrap()],
        );
        std::fs::write(other.join(file), msg).unwrap();
        git(&other, &["add", file]);
        git(&other, &["commit", "-m", msg]);
        git(&other, &["push", "origin", "main"]);
        git(&other, &["rev-parse", "HEAD"])
    }

    fn target(repo: PathBuf, built_sha: String) -> Target {
        Target { repo, built_sha }
    }

    #[test]
    fn up_to_date_is_no_update() {
        let (_root, _bare, work, sha) = repo_pair();
        assert_eq!(check(&target(work, sha)).unwrap(), None);
    }

    #[test]
    fn an_unpushed_local_commit_is_not_an_update() {
        let (_root, _bare, work, _initial) = repo_pair();
        std::fs::write(work.join("local.txt"), "wip\n").unwrap();
        git(&work, &["add", "local.txt"]);
        git(&work, &["commit", "-m", "local work"]);
        let local = git(&work, &["rev-parse", "HEAD"]);
        assert_eq!(check(&target(work, local)).unwrap(), None);
    }

    #[test]
    fn an_unfetched_remote_commit_is_an_update() {
        let (root, bare, work, initial) = repo_pair();
        let remote_sha = push_remote_commit(root.path(), &bare, "next.txt", "new feature");
        let update = check(&target(work, initial)).unwrap().expect("an update");
        assert_eq!(update.remote_sha, remote_sha);
        assert_eq!(update.remote_name, "origin");
        assert_eq!(update.ahead_by, None);
    }

    #[test]
    fn fetched_remote_commits_are_counted() {
        let (root, bare, work, initial) = repo_pair();
        push_remote_commit(root.path(), &bare, "a.txt", "first");
        let remote_sha = push_remote_commit(root.path(), &bare, "b.txt", "second");
        git(&work, &["fetch", "origin"]);
        let update = check(&target(work, initial)).unwrap().expect("an update");
        assert_eq!(update.remote_sha, remote_sha);
        assert_eq!(update.ahead_by, Some(2));
    }

    #[test]
    fn a_diverged_branch_still_sees_the_remote_update() {
        let (root, bare, work, _initial) = repo_pair();
        std::fs::write(work.join("local.txt"), "local\n").unwrap();
        git(&work, &["add", "local.txt"]);
        git(&work, &["commit", "-m", "local"]);
        let local = git(&work, &["rev-parse", "HEAD"]);
        let remote_sha = push_remote_commit(root.path(), &bare, "remote.txt", "remote");
        let update = check(&target(work, local)).unwrap().expect("an update");
        assert_eq!(update.remote_sha, remote_sha);
    }

    #[test]
    fn detect_needs_a_checkout_and_a_sha() {
        let (_root, _bare, work, sha) = repo_pair();
        assert_eq!(Target::detect(&work, &sha), None, "no install.sh");
        std::fs::write(work.join("install.sh"), "").unwrap();
        assert!(Target::detect(&work, &sha).is_some());
        assert_eq!(Target::detect(&work, ""), None);
        assert_eq!(Target::detect(&work.join("missing"), &sha), None);
    }

    #[test]
    fn parses_remote_urls() {
        let expected = |host: &str| Some((host.into(), "turbineBMW".into(), "Rustle".into()));
        assert_eq!(
            parse_remote_url("git@github_personal:turbineBMW/Rustle.git"),
            expected("github_personal")
        );
        assert_eq!(
            parse_remote_url("https://github.com/turbineBMW/Rustle.git"),
            expected("github.com")
        );
        assert_eq!(
            parse_remote_url("ssh://git@github.com:22/turbineBMW/Rustle"),
            expected("github.com")
        );
        assert_eq!(parse_remote_url("/tmp/bare.git"), None);
    }

    #[test]
    fn guesses_the_gh_account_from_owner_or_alias() {
        let accounts = vec!["work".to_string(), "turbineBMW".to_string()];
        let remote = |host: &str, owner: &str| Remote {
            name: "origin".into(),
            host: host.into(),
            owner: owner.into(),
            repo: "Rustle".into(),
        };
        assert_eq!(
            guess_account(&accounts, &remote("github.com", "TurbineBMW")),
            Some("turbineBMW".into())
        );
        assert_eq!(
            guess_account(&accounts, &remote("github_work", "someorg")),
            Some("work".into())
        );
        assert_eq!(
            guess_account(&accounts, &remote("github.com", "someorg")),
            None
        );
    }

    #[test]
    fn parses_github_commit_and_compare_payloads() {
        let commit = serde_json::json!({
            "sha": "0123456789abcdef0123456789abcdef01234567",
            "commit": { "message": "Add update button\n\nLonger body." }
        });
        assert_eq!(
            parse_commit_head(&commit),
            Some((
                "0123456789abcdef0123456789abcdef01234567".into(),
                Some("Add update button".into())
            ))
        );
        assert_eq!(
            parse_ahead_by(&serde_json::json!({ "ahead_by": 4 })),
            Some(4)
        );
        assert_eq!(parse_ahead_by(&serde_json::json!({ "ahead_by": 0 })), None);
        assert_eq!(
            parse_ls_remote("0123456789abcdef0123456789abcdef01234567\trefs/heads/main\n"),
            Some("0123456789abcdef0123456789abcdef01234567".into())
        );
    }

    #[test]
    fn strips_ansi_escape_sequences() {
        assert_eq!(
            strip_ansi("\x1b[1;32m   Compiling\x1b[0m rustle v0.1.0\n"),
            "   Compiling rustle v0.1.0\n"
        );
        assert_eq!(strip_ansi("\x1b]0;title\x07hello"), "hello");
    }
}
