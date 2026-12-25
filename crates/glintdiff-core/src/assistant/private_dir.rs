//! A private, empty directory to start an agent or a provider's MCP server in instead of the
//! repository under review.
//!
//! Agent programs act on the directory they are started in before the reviewer has asked for
//! anything, where no tool call shows it and nothing can be refused: Claude Code and its ACP
//! adapter run the hooks of that directory's `.claude/settings.json`, opencode loads its plugin
//! modules and starts the MCP servers of its `opencode.json`, GitHub Copilot CLI runs its
//! `.github/hooks`, Grok does the same in a folder the reviewer once trusted, and most of them
//! load its instruction files. The branch under review controls those files. So no agent is
//! started in the repository: each one gets a directory of GlintDiff's own as its working
//! directory and session directory, and reaches the repository only through the review tools.
//!
//! The MCP servers of the providers (`[mcp_servers]` started over stdio) get such a directory
//! too, one per connection, for the same reason: they are usually started through a launcher,
//! and `npx` takes the registry, `node-options` and even the program itself from the
//! `.npmrc`, `package.json` and `node_modules` of the directory it runs in.
//!
//! The directory is a security boundary, so it is made to hold nothing an agent could pick up:
//!
//! - It is created for one agent launch and removed when that agent has ended. It is created
//!   with a non-recursive `mkdir`, which fails when anything is already at that path (a symlink
//!   included), so a directory that exists, whoever made it, is never used. Its name carries
//!   128 random bits, so nobody can have put something there first to make the launch fail.
//! - A session that is continued gets the directory again at the path it had, made new in the
//!   same way ([`PrivateDir::create_for`]). Agents remember where a session was created:
//!   agy keeps that directory as its workspace when it loads the session elsewhere, and with
//!   the directory gone it took its rules and skills from the repository around the temporary
//!   directory. When the path is taken, the session is not continued at all.
//! - It is an empty Git repository of its own. An agent that looks for the repository its
//!   directory is in, by walking up to the nearest `.git` or by asking `git`, finds this one
//!   and stops there, so a repository further up (a world-writable `/tmp`, a home directory
//!   kept in Git) cannot supply hooks or instructions. The repository is written file by file
//!   here: no Git template is copied in and no Git configuration of the user is read. An agent
//!   that walks further up regardless (opencode does) needs its own switch on top of this.
//! - It holds an empty `package.json`. npm does not stop at a `.git`: it takes the nearest
//!   directory above that has a `package.json` or a `node_modules` as the project, and reads
//!   that project's `.npmrc` and runs its `node_modules/.bin`. A `/tmp/package.json` someone
//!   else put in a shared temporary directory would otherwise be the project of every `npx`
//!   started here. With the file here, this directory is the project, and it has no `.npmrc`
//!   and no `node_modules`.
//! - Removal never leaves the directory. The agent may have written into it, so before
//!   anything is deleted the path must still be the directory that was created, not a link put
//!   in its place, and what is in it is deleted without following a link.
//!
//! On Unix it is also verified to be the user's alone:
//!
//! - It is readable and writable by its owner only (mode `0700`), and its owner is the user
//!   GlintDiff runs as.
//! - The directory it is created in must be one where no stranger can replace it: owned by
//!   that user or by root, and not writable by everyone unless it is sticky, like `/tmp`.
//! - It is known again at removal by its device and file number.
//!
//! Elsewhere (Windows) there are no modes to check, so none of that is verified: the directory
//! is as private as the temporary directory it is created in, which for a user's own `%TEMP%`
//! means that user, and it is known again at removal by its creation time.
//!
//! A process is put into the directory with [`PrivateDir::host`], which also removes
//! [`REDIRECTING_GIT_VARIABLES`] from its environment: with them `git` would answer for the
//! repository they name. Nothing else is taken out of the environment: a search path or
//! another variable of the reviewer's that names a place inside the repository stays.
//!
//! Directories above are looked at only to choose where the directory is made
//! ([`launch_root`]): a temporary directory that others can write to, or that lies below one,
//! gives way to `$XDG_RUNTIME_DIR` where that is closed. When neither is, the temporary
//! directory is used all the same, and an agent that reads instruction files from every
//! directory above its own reads what is in a shared `/tmp`. Access control lists are not
//! looked at. The one place that is refused outright is a temporary directory inside the
//! repository under review ([`inside_repository`]).

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Environment variables that make `git` use another repository than the one the working
/// directory is in. The last two carry configuration given on a `git` command line
/// (`git -c core.worktree=… <alias>`), which can name a work tree as well.
pub(crate) const REDIRECTING_GIT_VARIABLES: [&str; 10] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
];

/// First part of the name of an agent's directory; 32 hexadecimal digits follow.
const NAME_PREFIX: &str = "glintdiff-assistant-";

/// First part of the name of an MCP server's directory; 32 hexadecimal digits follow.
const SERVER_NAME_PREFIX: &str = "glintdiff-mcp-";

/// Files next to the empty repository, with their content: the `package.json` that makes the
/// directory itself npm's project, so npm looks no further up.
const TOP_LEVEL_FILES: [(&str, &str); 1] = [("package.json", "{}\n")];

/// How often a new name is tried when the chosen one is taken.
const NAME_ATTEMPTS: usize = 8;

/// Files of the empty repository, relative to its `.git`, with their content.
const REPOSITORY_FILES: [(&str, &str); 2] = [
    ("HEAD", "ref: refs/heads/main\n"),
    (
        "config",
        "[core]\n\trepositoryformatversion = 0\n\tbare = false\n",
    ),
];

/// Empty directories of the empty repository, relative to its `.git`.
const REPOSITORY_DIRS: [&str; 2] = ["objects", "refs"];

/// The directory of one agent launch or one MCP server connection. Dropping it removes the
/// directory; [`PrivateDir::remove`]
/// does the same and says what it found.
#[derive(Debug)]
pub(crate) struct PrivateDir {
    path: PathBuf,
    /// Which directory was created at `path`, to know it again when it is removed.
    identity: DirIdentity,
    removed: bool,
}

/// What tells the created directory from another one at the same path: on Unix its device and
/// file number and who owns it, elsewhere when it was created.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DirIdentity {
    device: u64,
    file: u64,
    owner: u32,
}

#[cfg(not(unix))]
#[derive(Debug, Clone, Copy)]
struct DirIdentity {
    created: Option<std::time::SystemTime>,
}

/// A directory whose creation time cannot be read is not known again: it is never taken for
/// the one that was created.
#[cfg(not(unix))]
impl PartialEq for DirIdentity {
    fn eq(&self, other: &Self) -> bool {
        matches!((self.created, other.created), (Some(a), Some(b)) if a == b)
    }
}

/// What GlintDiff keeps of an agent's session between questions: the agent's id for it and the
/// name of the private directory it was created in. Callers carry it as one string they do
/// not look into.
///
/// An agent remembers the directory a session was created in, so a session is continued only
/// in a directory at that same path ([`PrivateDir::create_for`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct KeptSession {
    pub(crate) dir_name: String,
    pub(crate) id: String,
}

impl KeptSession {
    /// Reads what [`KeptSession::stored`] wrote. Anything else is no session to continue.
    pub(crate) fn parse(stored: &str) -> Option<Self> {
        let (dir_name, id) = stored.split_once('/')?;
        (is_own_name(dir_name) && !id.is_empty()).then(|| Self {
            dir_name: dir_name.to_string(),
            id: id.to_string(),
        })
    }

    pub(crate) fn stored(&self) -> String {
        format!("{}/{}", self.dir_name, self.id)
    }
}

/// What removing the directory found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Removal {
    /// It held what GlintDiff created and nothing else.
    Clean,
    /// Something else had been written into it; those entries were removed with it.
    Unexpected(Vec<String>),
    /// It could not be removed completely.
    Failed { path: PathBuf, error: String },
    /// Something else was at its path, so nothing was deleted. A link there was taken away.
    Replaced { path: PathBuf },
}

impl Removal {
    /// What the reviewer is told, if anything.
    pub(crate) fn notice(&self) -> Option<String> {
        match self {
            Self::Clean => None,
            Self::Unexpected(names) => Some(format!(
                "The agent's temporary session directory held files GlintDiff did not create \
                 ({}). They were removed with the directory.",
                names.join(", ")
            )),
            Self::Failed { path, error } => Some(format!(
                "The agent's temporary session directory could not be removed ({error}). It is \
                 safe to delete: {}",
                path.display()
            )),
            Self::Replaced { path } => Some(format!(
                "The agent's temporary session directory was replaced by something else while \
                 the agent ran, so GlintDiff deleted nothing there: {}",
                path.display()
            )),
        }
    }
}

impl PrivateDir {
    /// Creates the directory under `root`, which must exist, under a new name.
    ///
    /// On Unix a `root` where another user could replace the directory is refused. Elsewhere
    /// that cannot be checked, and the directory is only as private as `root` is.
    pub(crate) fn create_in(root: &Path) -> io::Result<Self> {
        Self::create_new(&resolve_root(root)?, NAME_PREFIX)
    }

    /// Creates the directory a provider's MCP server is started in, under `root` and under a
    /// new name of its own kind (`glintdiff-mcp-…`), with the same layout and checks as an
    /// agent's.
    pub(crate) fn create_for_server(root: &Path) -> io::Result<Self> {
        Self::create_new(&resolve_root(root)?, SERVER_NAME_PREFIX)
    }

    /// The directory for one question, and whether the session kept from the question before
    /// may be continued in it.
    ///
    /// A session that is continued gets its directory again at the path it had: an agent
    /// remembers where its session was created, and one that looks there again must find
    /// GlintDiff's empty repository, not nothing (from where it would walk up to whatever
    /// lies around) and not what someone else put at that path meanwhile. The directory is
    /// made new all the same, by the same non-recursive `mkdir` and with the same checks.
    ///
    /// When something is already at that path, it is left alone, the directory gets a new
    /// name, and the answer is `false`: the session must not be continued, because the agent
    /// would look at a place that is not GlintDiff's. Without a kept session the directory is
    /// new and there is nothing to continue.
    pub(crate) fn create_for(root: &Path, kept: Option<&KeptSession>) -> io::Result<(Self, bool)> {
        let Some(kept) = kept else {
            return Ok((Self::create_in(root)?, false));
        };
        let dir = Self::create_again_in(root, &kept.dir_name)?;
        let same_place = dir.name() == kept.dir_name;
        Ok((dir, same_place))
    }

    /// Creates the directory under `root` again under the name an earlier launch had. When
    /// `name` is not a name of GlintDiff's or something is already at that path, the
    /// directory gets a new name instead; [`PrivateDir::name`] tells which it was.
    fn create_again_in(root: &Path, name: &str) -> io::Result<Self> {
        let root = resolve_root(root)?;
        if is_own_name(name) {
            match Self::create_at(&root, root.join(name)) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                created => return created,
            }
        }
        Self::create_new(&root, NAME_PREFIX)
    }

    fn create_new(root: &Path, prefix: &str) -> io::Result<Self> {
        let mut last_error = None;
        for _ in 0..NAME_ATTEMPTS {
            let path = root.join(format!("{prefix}{}", random_name()));
            match Self::create_at(root, path) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    last_error = Some(error);
                }
                created => return created,
            }
        }
        Err(last_error.unwrap_or_else(|| io::Error::other("no free directory name")))
    }

    /// Creates the directory at `path`, directly under the resolved `root`. Something already
    /// at `path` is an `AlreadyExists` error and is left alone.
    fn create_at(root: &Path, path: PathBuf) -> io::Result<Self> {
        make_private_dir(&path)?;
        let identity = identity_of(&std::fs::symlink_metadata(&path)?);
        let dir = Self {
            path,
            identity,
            removed: false,
        };
        // On failure `dir` is dropped, which removes what was created so far.
        check_root(root, &identity)?;
        dir.check_empty_and_private()?;
        dir.write_empty_repository()?;
        dir.check_holds_only_the_repository()?;
        Ok(dir)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The directory's name under the directory it was created in.
    pub(crate) fn name(&self) -> String {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// Makes `command` start in the directory, with nothing in its environment that leads to
    /// another repository: the variables that point `git` elsewhere are removed, and so is the
    /// shell's record of the directory GlintDiff itself was started in. Everything that starts
    /// an agent goes through here, so the directory and the environment cannot come apart.
    pub(crate) fn host(&self, command: &mut Command) {
        command.current_dir(&self.path);
        for variable in REDIRECTING_GIT_VARIABLES {
            command.env_remove(variable);
        }
        command.env("PWD", &self.path).env_remove("OLDPWD");
    }

    fn git_dir(&self) -> PathBuf {
        self.path.join(".git")
    }

    fn check_empty_and_private(&self) -> io::Result<()> {
        let meta = std::fs::symlink_metadata(&self.path)?;
        if !meta.is_dir() {
            return Err(io::Error::other("the session directory is not a directory"));
        }
        if !is_private(&meta) {
            return Err(io::Error::other(
                "the session directory is open to other users",
            ));
        }
        if !entry_names(&self.path)?.is_empty() {
            return Err(io::Error::other("the session directory is not empty"));
        }
        Ok(())
    }

    fn write_empty_repository(&self) -> io::Result<()> {
        let git_dir = self.git_dir();
        make_private_dir(&git_dir)?;
        for (name, content) in REPOSITORY_FILES {
            std::fs::write(git_dir.join(name), content)?;
        }
        for name in REPOSITORY_DIRS {
            make_private_dir(&git_dir.join(name))?;
        }
        for (name, content) in TOP_LEVEL_FILES {
            std::fs::write(self.path.join(name), content)?;
        }
        Ok(())
    }

    /// The last check before the directory is handed out: it holds the repository and nothing
    /// else, and it is still the private directory of the user who wrote that repository.
    fn check_holds_only_the_repository(&self) -> io::Result<()> {
        if !self.unexpected_entries().is_empty() {
            return Err(io::Error::other(
                "the session directory holds more than GlintDiff wrote",
            ));
        }
        let dir = std::fs::symlink_metadata(&self.path)?;
        if !dir.is_dir() || !is_private(&dir) || identity_of(&dir) != self.identity {
            return Err(io::Error::other(
                "the session directory is not private to this user",
            ));
        }
        Ok(())
    }

    /// Entries that are not part of what GlintDiff wrote, as paths relative to the directory.
    /// A listing that fails counts as unexpected content.
    fn unexpected_entries(&self) -> Vec<String> {
        let mut unexpected = Vec::new();
        match entry_names(&self.path) {
            Ok(names) => unexpected.extend(names.into_iter().filter(|name| {
                name != ".git" && !TOP_LEVEL_FILES.iter().any(|(file, _)| file == name)
            })),
            Err(_) => unexpected.push("?".to_string()),
        }
        let known = |name: &str| {
            REPOSITORY_FILES.iter().any(|(file, _)| *file == name)
                || REPOSITORY_DIRS.contains(&name)
        };
        // A `.git` that is no longer a directory of its own (a link, a file) is not looked
        // into: what it points to is not part of this directory.
        match std::fs::symlink_metadata(self.git_dir()) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                unexpected.push(".git (replaced)".to_string());
                unexpected.sort();
                return unexpected;
            }
            Err(_) => {
                unexpected.sort();
                return unexpected;
            }
        }
        match entry_names(&self.git_dir()) {
            Ok(names) => unexpected.extend(
                names
                    .into_iter()
                    .filter(|name| !known(name))
                    .map(|name| format!(".git/{name}")),
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => unexpected.push(".git/?".to_string()),
        }
        for name in REPOSITORY_DIRS {
            let inner = self.git_dir().join(name);
            if !std::fs::symlink_metadata(&inner).is_ok_and(|meta| meta.is_dir()) {
                continue;
            }
            if let Ok(names) = entry_names(&inner) {
                unexpected.extend(
                    names
                        .into_iter()
                        .map(|inner| format!(".git/{name}/{inner}")),
                );
            }
        }
        unexpected.sort();
        unexpected
    }

    /// Removes the directory and says whether it held only what GlintDiff created.
    pub(crate) fn remove(mut self) -> Removal {
        self.remove_now()
    }

    fn remove_now(&mut self) -> Removal {
        if self.removed {
            return Removal::Clean;
        }
        self.removed = true;
        let Ok(meta) = std::fs::symlink_metadata(&self.path) else {
            return Removal::Clean;
        };
        // The agent could write here, so the path is looked at before anything is deleted
        // through it. Something else in its place is not GlintDiff's to delete; a link is only
        // taken away, never followed.
        if identity_of(&meta) != self.identity || !meta.is_dir() {
            if meta.file_type().is_symlink() {
                remove_link(&self.path);
            }
            return Removal::Replaced {
                path: self.path.clone(),
            };
        }
        let unexpected = self.unexpected_entries();
        // `remove_dir_all` does not follow symbolic links, at the top or below: a link is
        // removed and the tree behind it is left alone.
        match std::fs::remove_dir_all(&self.path) {
            Ok(()) if unexpected.is_empty() => Removal::Clean,
            Ok(()) => Removal::Unexpected(unexpected),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Removal::Clean,
            Err(error) => Removal::Failed {
                path: self.path.clone(),
                error: error.to_string(),
            },
        }
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        let _ = self.remove_now();
    }
}

/// The working tree a Code Mode agent is started in, the one exception to the private
/// directory (Core Invariant #8): only after [`super::code_mode::code_mode_refusal`] found
/// nothing to refuse. The reviewer chose to have the agent work there, so it is started in the
/// worktree's canonical working tree; everything else is as strict as [`PrivateDir::host`]:
///
/// - the variables that point `git` at another repository are removed, and `PWD` names the
///   working tree while `OLDPWD` is removed, so nothing inherited can send the agent's `git`
///   to another repository or worktree than the one it runs in;
/// - a relative command is refused, as [`super::agent_process::AgentProcess`] refuses it, and
///   so is an absolute one that lies inside the working tree;
/// - a bare program name is looked up on `PATH` here, before the process starts, with every
///   entry that is not an absolute path or lies inside the working tree skipped: the system
///   would look such an entry up from the working tree, which could then supply the program;
/// - the agent's own `PATH` has those entries removed too, so nothing the agent (or a launcher
///   script in front of it) runs by name comes from the working tree either.
#[derive(Debug)]
pub(crate) struct RepoHost {
    /// The working tree as the agent is given it.
    workdir: PathBuf,
    /// The same as the system resolves it, which other paths are compared with.
    resolved: PathBuf,
}

impl RepoHost {
    /// The host for the working tree `workdir`, which must be a directory.
    pub(crate) fn new(workdir: &Path) -> io::Result<Self> {
        let resolved = workdir.canonicalize()?;
        if !resolved.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "the working tree is not a directory",
            ));
        }
        Ok(Self {
            workdir: crate::paths::plain(resolved.clone()),
            resolved,
        })
    }

    /// The working tree with its links resolved, as programs are given it.
    pub(crate) fn path(&self) -> &Path {
        &self.workdir
    }

    /// The process for `argv`, started in the working tree: the program resolved as described
    /// above, and [`RepoHost::host`] applied. The caller adds the arguments' environment and
    /// pipes, and starts it through [`super::agent_process::AgentProcess::spawn`].
    pub(crate) fn command(&self, argv: &[String]) -> io::Result<Command> {
        self.command_with_path(argv, std::env::var_os("PATH"))
    }

    fn command_with_path(
        &self,
        argv: &[String],
        path_var: Option<std::ffi::OsString>,
    ) -> io::Result<Command> {
        let Some((program, args)) = argv.split_first() else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "no command"));
        };
        let program = self.resolve_program(program, path_var.clone())?;
        let mut command = Command::new(program);
        command.args(args);
        match path_var {
            Some(value) => command.env("PATH", value),
            None => command.env_remove("PATH"),
        };
        self.host(&mut command);
        Ok(command)
    }

    /// Makes `command` start in the working tree, with nothing in its environment that leads
    /// to another repository, and a `PATH` without the entries the working tree could supply
    /// a program through: the one the command sets, else GlintDiff's own.
    pub(crate) fn host(&self, command: &mut Command) {
        command.current_dir(&self.workdir);
        for variable in REDIRECTING_GIT_VARIABLES {
            command.env_remove(variable);
        }
        command.env("PWD", &self.workdir).env_remove("OLDPWD");
        let set = command
            .get_envs()
            .find(|(key, _)| *key == std::ffi::OsStr::new("PATH"))
            .map(|(_, value)| value.map(std::ffi::OsStr::to_os_string));
        let path_var = match set {
            Some(value) => value,
            None => std::env::var_os("PATH"),
        };
        match path_var.and_then(|value| self.clean_path(&value)) {
            Some(value) => command.env("PATH", value),
            None => command.env_remove("PATH"),
        };
    }

    /// `PATH` without its relative entries and the entries inside the working tree, or `None`
    /// when nothing is left.
    fn clean_path(&self, value: &std::ffi::OsStr) -> Option<std::ffi::OsString> {
        let kept: Vec<PathBuf> = std::env::split_paths(value)
            .filter(|dir| dir.is_absolute() && !self.lies_inside(dir))
            .collect();
        if kept.is_empty() {
            return None;
        }
        std::env::join_paths(kept).ok()
    }

    fn resolve_program(
        &self,
        program: &str,
        path_var: Option<std::ffi::OsString>,
    ) -> io::Result<PathBuf> {
        let path = Path::new(program);
        if super::agent_process::is_relative_path(path.as_os_str()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the command is a relative path, which would be looked up in the directory \
                 GlintDiff was started in; give the program's name or its absolute path",
            ));
        }
        if path.is_absolute() {
            // The program the working tree holds is never the one started, however it is
            // named: a link inside it that leads out is inside it too.
            if [&self.workdir, &self.resolved]
                .iter()
                .any(|tree| path.starts_with(tree))
                || self.lies_inside(path)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "the command lies inside the working tree the agent would change; give a \
                     program installed outside it",
                ));
            }
            return Ok(path.to_path_buf());
        }
        let entries = path_var.map(|value| std::env::split_paths(&value).collect::<Vec<_>>());
        for dir in entries.unwrap_or_default() {
            if !dir.is_absolute() || self.lies_inside(&dir) {
                continue;
            }
            for name in program_file_names(program) {
                let candidate = dir.join(&name);
                if is_program_file(&candidate) {
                    return Ok(candidate);
                }
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("`{program}` was not found on PATH outside the working tree"),
        ))
    }

    /// Whether `dir` is the working tree or lies inside it, also when written another way. A
    /// path that does not exist yet is judged by its nearest existing parent with the rest
    /// added, so a directory created later inside the working tree counts as inside now; a
    /// path that cannot be judged that way (a link that leads nowhere, a `..` below what
    /// exists) counts as inside.
    fn lies_inside(&self, dir: &Path) -> bool {
        let mut existing = dir;
        let mut missing: Vec<&std::ffi::OsStr> = Vec::new();
        while std::fs::symlink_metadata(existing).is_err() {
            // A path that ends in `..` has no name to add back.
            let (Some(name), Some(parent)) = (existing.file_name(), existing.parent()) else {
                return true;
            };
            missing.push(name);
            existing = parent;
        }
        let Ok(mut resolved) = existing.canonicalize() else {
            return true;
        };
        for name in missing.iter().rev() {
            resolved.push(name);
        }
        resolved.starts_with(&self.resolved)
    }
}

/// The file names a program name stands for: itself, and on Windows with the extensions the
/// system runs.
fn program_file_names(program: &str) -> Vec<String> {
    if cfg!(windows) && Path::new(program).extension().is_none() {
        [".exe", ".cmd", ".bat", ".com"]
            .iter()
            .map(|ext| format!("{program}{ext}"))
            .collect()
    } else {
        vec![program.to_string()]
    }
}

#[cfg(unix)]
fn is_program_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_program_file(path: &Path) -> bool {
    path.is_file()
}

/// The directory the private directories are created in: the system's temporary directory
/// when nobody else can put anything in it or in a directory above it, else
/// `$XDG_RUNTIME_DIR` (`/run/user/<uid>` on Linux) when that is closed in the same way, else
/// the temporary directory all the same.
///
/// What lies above matters because launchers look there: `npx <name>` runs a
/// `node_modules/.bin/<name>` it finds in any directory above the one it runs in, and the
/// `package.json` of a directory above makes that directory npm's project. In a temporary
/// directory every user can write to (`/tmp` on Linux), anyone can put those there.
///
/// macOS gives every user a temporary directory of their own, so this is the temporary
/// directory there. Windows has no modes to look at; its `%TEMP%` is the user's own and is
/// taken as it is.
pub(crate) fn launch_root() -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    choose_launch_root(std::env::temp_dir(), runtime, |path| {
        is_closed_up_to(path, Path::new("/"))
    })
}

/// The first of `temp` and `runtime` that `closed` accepts, else `temp`.
fn choose_launch_root(
    temp: PathBuf,
    runtime: Option<PathBuf>,
    closed: impl Fn(&Path) -> bool,
) -> PathBuf {
    if closed(&temp) {
        return temp;
    }
    match runtime {
        Some(runtime) if closed(&runtime) => runtime,
        _ => temp,
    }
}

/// Whether nobody but the user can put anything into `dir` or into a directory above it, up to
/// and including `top`: `dir` is the user's, and it and every directory above are the user's
/// or root's and writable by their owner only. A sticky directory (`/tmp`) does not pass: in
/// one, anyone can still create a `node_modules` or a `package.json` of their own.
#[cfg(unix)]
fn is_closed_up_to(dir: &Path, top: &Path) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let Ok(dir) = std::fs::canonicalize(dir) else {
        return false;
    };
    let top = std::fs::canonicalize(top).unwrap_or_else(|_| top.to_path_buf());
    if !dir.starts_with(&top)
        || !gix::sec::identity::is_path_owned_by_current_user(&dir).unwrap_or(false)
    {
        return false;
    }
    let user = match std::fs::metadata(&dir) {
        Ok(meta) if meta.is_dir() => meta.uid(),
        _ => return false,
    };
    for path in dir.ancestors() {
        let Ok(meta) = std::fs::metadata(path) else {
            return false;
        };
        let owned = meta.uid() == user || meta.uid() == 0;
        if !owned || meta.permissions().mode() & 0o022 != 0 {
            return false;
        }
        if path == top {
            break;
        }
    }
    true
}

#[cfg(not(unix))]
fn is_closed_up_to(dir: &Path, _top: &Path) -> bool {
    dir.is_dir()
}

/// The variable that names the temporary directory on this system, for what the reviewer is
/// told.
fn temp_variable() -> &'static str {
    if cfg!(windows) { "TMP" } else { "TMPDIR" }
}

/// What the reviewer is told when the directory `program` is started in could not be created
/// under `root`.
pub(crate) fn creation_failed(program: &str, root: &Path, error: &io::Error) -> String {
    format!(
        "GlintDiff could not create the private directory `{program}` is started in: {error}. \
         An agent is never started in the repository under review. The directory is created in \
         the system's temporary directory ({}), which has to exist and be yours or the \
         system's; set {} to such a directory.",
        root.display(),
        temp_variable()
    )
}

/// What the reviewer is told when `root`, the directory agents get their directories in, lies
/// inside `repository`, the repository under review; `None` when it does not.
///
/// A directory there would be inside the repository after all: the empty repository in it
/// stops an agent that looks for the nearest `.git`, and nothing stops one that looks further.
pub(crate) fn inside_repository(root: &Path, repository: &Path) -> Option<String> {
    let root = std::fs::canonicalize(root).ok()?;
    let repository = std::fs::canonicalize(repository).ok()?;
    root.starts_with(&repository).then(|| {
        format!(
            "The temporary directory ({}) is inside the repository under review. An agent is \
             started in a directory of its own outside the repository, so that nothing in the \
             repository reaches it except through the review tools. Set {} to a directory \
             outside the repository.",
            crate::paths::plain(root).display(),
            temp_variable()
        )
    })
}

/// Whether `name` is a name [`PrivateDir`] gives its directories: the prefix and 32
/// hexadecimal digits, so nothing in it can lead out of the directory it is created in.
pub(crate) fn is_own_name(name: &str) -> bool {
    name.strip_prefix(NAME_PREFIX).is_some_and(|random| {
        random.len() == 32
            && random
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    })
}

/// The directory to create in, as the path the agent is given for its directory. On Unix
/// links in it are resolved, so the path is the one a program started there reports itself.
#[cfg(unix)]
fn resolve_root(root: &Path) -> io::Result<PathBuf> {
    std::fs::canonicalize(root)
}

/// Elsewhere the path is only made absolute: resolving it on Windows yields a `\\?\` path,
/// which programs started through `cmd.exe` cannot have as their directory.
#[cfg(not(unix))]
fn resolve_root(root: &Path) -> io::Result<PathBuf> {
    std::path::absolute(root)
}

/// Names of the entries of `dir`.
fn entry_names(dir: &Path) -> io::Result<Vec<String>> {
    std::fs::read_dir(dir)?
        .map(|entry| entry.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect()
}

/// Creates one directory, on Unix for the owner only. Fails when the path exists.
#[cfg(unix)]
fn make_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(not(unix))]
fn make_private_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir(path)
}

/// Whether nobody but the owner may read, write, or enter the directory. Where that cannot be
/// told (no modes), nothing is claimed and nothing is refused.
#[cfg(unix)]
fn is_private(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o077 == 0
}

#[cfg(not(unix))]
fn is_private(_meta: &std::fs::Metadata) -> bool {
    true
}

/// Which directory `meta` describes.
#[cfg(unix)]
fn identity_of(meta: &std::fs::Metadata) -> DirIdentity {
    use std::os::unix::fs::MetadataExt;
    DirIdentity {
        device: meta.dev(),
        file: meta.ino(),
        owner: meta.uid(),
    }
}

#[cfg(not(unix))]
fn identity_of(meta: &std::fs::Metadata) -> DirIdentity {
    DirIdentity {
        created: meta.created().ok(),
    }
}

/// Refuses a directory to create in where another user could put a directory of their own in
/// place of the one just made, whose identity is `made`.
#[cfg(unix)]
fn check_root(root: &Path, made: &DirIdentity) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let meta = std::fs::metadata(root)?;
    let mode = meta.permissions().mode();
    let owned = meta.uid() == made.owner || meta.uid() == 0;
    let others_write = mode & 0o002 != 0;
    let sticky = mode & 0o1000 != 0;
    if owned && (!others_write || sticky) {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "other users can replace what is in {}",
            root.display()
        )))
    }
}

#[cfg(not(unix))]
fn check_root(_root: &Path, _made: &DirIdentity) -> io::Result<()> {
    Ok(())
}

/// Takes away a link that was put where the directory was, without touching what it points to.
/// A link to a directory is a file on Unix and a directory entry of its own kind on Windows.
fn remove_link(path: &Path) {
    if std::fs::remove_file(path).is_err() {
        let _ = std::fs::remove_dir(path);
    }
}

/// 128 unpredictable bits as 32 hexadecimal digits.
///
/// A SHA-256 over two sources, so the name is unpredictable when either is: bytes from the
/// operating system's random device where there is one, and two outputs of the standard
/// library's randomly keyed hasher, whose keys the operating system seeds per process.
pub(crate) fn random_name() -> String {
    use std::hash::{BuildHasher, Hasher};

    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    for _ in 0..2 {
        let keyed = std::collections::hash_map::RandomState::new();
        hasher.update(keyed.build_hasher().finish().to_le_bytes());
    }
    hasher.update(os_random_bytes());
    hasher.update(std::process::id().to_le_bytes());
    hex::encode(&hasher.finalize()[..16])
}

/// 32 bytes from `/dev/urandom`, or nothing where that cannot be read.
fn os_random_bytes() -> Vec<u8> {
    use std::io::Read;

    let mut bytes = vec![0_u8; 32];
    match std::fs::File::open("/dev/urandom").and_then(|mut file| file.read_exact(&mut bytes)) {
        Ok(()) => bytes,
        Err(_) => Vec::new(),
    }
}

/// What holds on every system: the layout, the launch into the directory, and removal.
#[cfg(test)]
mod portable_tests {
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let mut names = entry_names(dir).unwrap();
        names.sort();
        names
    }

    #[test]
    fn the_directory_is_new_holds_an_empty_repository_and_goes_when_removed() {
        let root = tempfile::tempdir().unwrap();
        let dir = PrivateDir::create_in(root.path()).unwrap();
        let path = dir.path().to_path_buf();
        assert!(path.is_absolute());
        let name = path.file_name().unwrap().to_str().unwrap();
        let random = name.strip_prefix(NAME_PREFIX).unwrap();
        assert_eq!(random.len(), 32);
        assert!(random.chars().all(|c| c.is_ascii_hexdigit()), "{name}");
        assert_eq!(names(&path), [".git", "package.json"]);
        assert_eq!(
            names(&path.join(".git")),
            ["HEAD", "config", "objects", "refs"]
        );
        // Each launch gets a directory of its own, next to the first.
        let other = PrivateDir::create_in(root.path()).unwrap();
        assert_ne!(other.path(), path);
        assert_eq!(other.path().parent(), path.parent());

        assert_eq!(dir.remove(), Removal::Clean);
        assert!(!path.exists());
        // What an agent wrote goes with the directory, and is named.
        std::fs::write(other.path().join("notes.txt"), "x").unwrap();
        let other_path = other.path().to_path_buf();
        assert_eq!(
            other.remove(),
            Removal::Unexpected(vec!["notes.txt".to_string()])
        );
        assert!(!other_path.exists());
        assert!(names(root.path()).is_empty());

        // A directory to create in that does not exist is an error, not a place made up.
        assert!(PrivateDir::create_in(&root.path().join("missing")).is_err());
    }

    #[test]
    fn a_continued_session_gets_its_directory_back_only_when_the_path_is_free() {
        let root = tempfile::tempdir().unwrap();
        let first = PrivateDir::create_in(root.path()).unwrap();
        let (name, path) = (first.name(), first.path().to_path_buf());
        assert!(is_own_name(&name), "{name}");
        assert_eq!(first.remove(), Removal::Clean);

        // The same path, made new: an empty repository and nothing else.
        let again = PrivateDir::create_again_in(root.path(), &name).unwrap();
        assert_eq!(again.path(), path);
        assert_eq!(again.name(), name);
        assert_eq!(names(&path), [".git", "package.json"]);

        // While it exists, or when anything else is at the path, the name is not used: what
        // is there is left alone and the directory gets a new name.
        let other = PrivateDir::create_again_in(root.path(), &name).unwrap();
        assert_ne!(other.name(), name);
        assert!(is_own_name(&other.name()));
        assert_eq!(names(&path), [".git", "package.json"]);
        drop(other);
        assert_eq!(again.remove(), Removal::Clean);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("AGENTS.md"), "planted").unwrap();
        let other = PrivateDir::create_again_in(root.path(), &name).unwrap();
        assert_ne!(other.name(), name);
        assert_eq!(names(&path), ["AGENTS.md"]);
        drop(other);

        // The session is continued in the first case only.
        let kept = KeptSession {
            dir_name: name.clone(),
            id: "sess-1".to_string(),
        };
        let (taken, continued) = PrivateDir::create_for(root.path(), Some(&kept)).unwrap();
        assert!(!continued);
        assert_ne!(taken.name(), name);
        drop(taken);
        std::fs::remove_dir_all(&path).unwrap();
        let (back, continued) = PrivateDir::create_for(root.path(), Some(&kept)).unwrap();
        assert!(continued);
        assert_eq!(back.path(), path);
        drop(back);
        let (fresh, continued) = PrivateDir::create_for(root.path(), None).unwrap();
        assert!(!continued);
        drop(fresh);
        assert_eq!(KeptSession::parse(&kept.stored()), Some(kept));
        // What is not a kept session is no session to continue.
        for stored in [
            "sess-1",
            "/sess-1",
            "../../etc/sess-1",
            "glintdiff-assistant-0123456789abcdef0123456789abcdef/",
            "glintdiff-assistant-0123/sess-1",
        ] {
            assert_eq!(KeptSession::parse(stored), None, "{stored}");
        }
        let nested = "glintdiff-assistant-0123456789abcdef0123456789abcdef/a/b";
        assert_eq!(KeptSession::parse(nested).unwrap().id, "a/b");

        // A name that is not GlintDiff's own names no path at all.
        for name in [
            "",
            "..",
            "glintdiff-assistant-",
            "glintdiff-assistant-../../../../etc",
            "glintdiff-assistant-0123456789abcdef0123456789abcdeF",
            "glintdiff-assistant-0123456789abcdef0123456789abcdef/x",
            "other-0123456789abcdef0123456789abcdef",
        ] {
            assert!(!is_own_name(name), "{name}");
            let dir = PrivateDir::create_again_in(root.path(), name).unwrap();
            assert!(is_own_name(&dir.name()));
            assert_eq!(dir.path().parent(), path.parent());
        }
    }

    #[test]
    fn the_temporary_directory_comes_first_then_the_runtime_directory_then_the_fallback() {
        let temp = PathBuf::from("/temp");
        let runtime = PathBuf::from("/run/user/1000");
        let closed = |accepted: &'static [&'static str]| {
            move |path: &Path| accepted.iter().any(|a| Path::new(a) == path)
        };
        // A closed temporary directory is used as it is.
        let all = closed(&["/temp", "/run/user/1000"]);
        assert_eq!(
            choose_launch_root(temp.clone(), Some(runtime.clone()), all),
            temp
        );
        // An open one gives way to a closed runtime directory.
        let only_runtime = closed(&["/run/user/1000"]);
        assert_eq!(
            choose_launch_root(temp.clone(), Some(runtime.clone()), only_runtime),
            runtime
        );
        // With neither closed, or no runtime directory, it is the temporary directory still:
        // a launch is never refused for this.
        let none = closed(&[]);
        assert_eq!(
            choose_launch_root(temp.clone(), Some(runtime.clone()), none),
            temp
        );
        assert_eq!(choose_launch_root(temp.clone(), None, closed(&[])), temp);
    }

    #[test]
    fn a_temporary_directory_inside_the_repository_is_refused() {
        let scratch = tempfile::tempdir().unwrap();
        let repository = scratch.path().join("repository");
        let inside = repository.join(".tmp");
        let beside = scratch.path().join("tmp");
        for dir in [&inside, &beside] {
            std::fs::create_dir_all(dir).unwrap();
        }
        // In the repository, at its root or below, also when the path is written another way.
        for root in [
            repository.clone(),
            inside.clone(),
            repository.join(".tmp").join("..").join(".tmp"),
        ] {
            let notice = inside_repository(&root, &repository).unwrap();
            assert!(
                notice.contains("inside the repository under review"),
                "{notice}"
            );
            assert!(notice.contains(temp_variable()), "{notice}");
        }
        // Next to it, above it, or with a name that only starts the same: not inside.
        std::fs::create_dir(scratch.path().join("repository-2")).unwrap();
        for root in [
            beside,
            scratch.path().to_path_buf(),
            scratch.path().join("repository-2"),
        ] {
            assert_eq!(inside_repository(&root, &repository), None, "{root:?}");
        }
        // A repository path that does not exist contains nothing.
        assert_eq!(
            inside_repository(&inside, &scratch.path().join("missing")),
            None
        );
    }

    #[test]
    fn a_hosted_command_starts_in_the_directory_without_the_way_back() {
        let root = tempfile::tempdir().unwrap();
        let dir = PrivateDir::create_in(root.path()).unwrap();
        let mut command = Command::new("agent");
        // What the caller set before does not survive.
        command
            .current_dir(root.path())
            .env("GIT_DIR", "/reviewed/repository/.git")
            .env("GIT_WORK_TREE", "/reviewed/repository")
            .env("OLDPWD", "/reviewed/repository")
            .env("PWD", "/reviewed/repository");
        dir.host(&mut command);

        assert_eq!(command.get_current_dir(), Some(dir.path()));
        let value = |name: &str| {
            command
                .get_envs()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.map(|v| v.to_os_string()))
        };
        // Removed from what the process inherits, not merely left unset.
        for variable in REDIRECTING_GIT_VARIABLES {
            assert_eq!(value(variable), Some(None), "{variable}");
        }
        assert_eq!(value("OLDPWD"), Some(None));
        assert_eq!(
            value("PWD"),
            Some(Some(dir.path().as_os_str().to_os_string()))
        );
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let mut names = entry_names(dir).unwrap();
        names.sort();
        names
    }

    #[test]
    fn the_directory_is_private_new_and_an_empty_repository_of_its_own() {
        let root = tempfile::tempdir().unwrap();
        let dir = PrivateDir::create_in(root.path()).unwrap();
        let path = dir.path().to_path_buf();

        assert_eq!(
            path.parent(),
            std::fs::canonicalize(root.path()).ok().as_deref()
        );
        let name = path.file_name().unwrap().to_str().unwrap();
        let random = name.strip_prefix(NAME_PREFIX).unwrap();
        assert_eq!(random.len(), 32);
        assert!(random.chars().all(|c| c.is_ascii_hexdigit()), "{name}");

        let mode = |p: &Path| std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o700);
        assert_eq!(mode(&path.join(".git")), 0o700);

        // Nothing but the repository GlintDiff wrote: no template, no hooks directory.
        assert_eq!(names(&path), [".git", "package.json"]);
        assert_eq!(
            names(&path.join(".git")),
            ["HEAD", "config", "objects", "refs"]
        );
        assert!(names(&path.join(".git/objects")).is_empty());
        assert!(names(&path.join(".git/refs")).is_empty());

        // Git finds the repository in the directory itself, not one further up.
        let found = gix::discover(&path).unwrap();
        assert_eq!(
            std::fs::canonicalize(found.git_dir()).unwrap(),
            path.join(".git")
        );
        assert!(found.head().unwrap().is_unborn());

        // Every launch gets a directory of its own.
        let other = PrivateDir::create_in(root.path()).unwrap();
        assert_ne!(other.path(), path);

        assert_eq!(dir.remove(), Removal::Clean);
        assert!(!path.exists());
        drop(other);
        assert!(names(root.path()).is_empty());
    }

    #[test]
    fn a_repository_further_up_is_not_the_one_git_finds() {
        // The temp directory sits inside a work tree with hooks and instructions of its own.
        let parent = tempfile::tempdir().unwrap();
        gix::init(parent.path()).unwrap();
        std::fs::create_dir_all(parent.path().join(".github/hooks")).unwrap();
        let root = parent.path().join("tmp");
        std::fs::create_dir(&root).unwrap();

        let dir = PrivateDir::create_in(&root).unwrap();
        let found = gix::discover(dir.path()).unwrap();
        assert_eq!(
            std::fs::canonicalize(found.workdir().unwrap()).unwrap(),
            dir.path()
        );
    }

    #[test]
    fn dropping_removes_the_directory() {
        let root = tempfile::tempdir().unwrap();
        let path = {
            let dir = PrivateDir::create_in(root.path()).unwrap();
            dir.path().to_path_buf()
        };
        assert!(!path.exists());
        assert!(names(root.path()).is_empty());
    }

    #[test]
    fn removal_reports_what_else_was_written_and_never_follows_a_link() {
        let root = tempfile::tempdir().unwrap();
        // A tree outside the directory that a link in it points to.
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(outside.path().join("kept")).unwrap();
        std::fs::write(outside.path().join("kept/file.txt"), "keep me").unwrap();

        let dir = PrivateDir::create_in(root.path()).unwrap();
        let path = dir.path().to_path_buf();
        std::fs::write(path.join("notes.txt"), "left by the agent").unwrap();
        std::fs::create_dir_all(path.join(".github/hooks")).unwrap();
        std::fs::write(path.join(".git/index"), "x").unwrap();
        std::fs::write(path.join(".git/objects/pack"), "x").unwrap();
        std::os::unix::fs::symlink(outside.path().join("kept"), path.join("link")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("kept"), path.join(".git/hooks")).unwrap();

        let removal = dir.remove();
        assert_eq!(
            removal,
            Removal::Unexpected(vec![
                ".git/hooks".to_string(),
                ".git/index".to_string(),
                ".git/objects/pack".to_string(),
                ".github".to_string(),
                "link".to_string(),
                "notes.txt".to_string(),
            ])
        );
        let notice = removal.notice().unwrap();
        assert!(notice.contains("notes.txt"), "{notice}");
        assert!(!path.exists());
        // What the links pointed to is untouched.
        assert_eq!(
            std::fs::read_to_string(outside.path().join("kept/file.txt")).unwrap(),
            "keep me"
        );
        assert_eq!(Removal::Clean.notice(), None);
    }

    /// A stand-in for the repository under review: the files removal must never reach.
    fn outside_repository() -> tempfile::TempDir {
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(outside.path().join(".git")).unwrap();
        std::fs::write(
            outside.path().join(".git/HEAD"),
            "ref: refs/heads/feature\n",
        )
        .unwrap();
        std::fs::write(outside.path().join(".git/config"), "[remote \"origin\"]\n").unwrap();
        std::fs::create_dir(outside.path().join(".git/objects")).unwrap();
        std::fs::create_dir(outside.path().join(".git/refs")).unwrap();
        outside
    }

    fn assert_untouched(outside: &Path) {
        assert_eq!(
            std::fs::read_to_string(outside.join(".git/HEAD")).unwrap(),
            "ref: refs/heads/feature\n"
        );
        assert_eq!(
            std::fs::read_to_string(outside.join(".git/config")).unwrap(),
            "[remote \"origin\"]\n"
        );
        assert!(outside.join(".git/objects").is_dir());
        assert!(outside.join(".git/refs").is_dir());
    }

    #[test]
    fn removal_does_not_go_through_a_git_directory_that_became_a_link() {
        let root = tempfile::tempdir().unwrap();
        let outside = outside_repository();
        let dir = PrivateDir::create_in(root.path()).unwrap();
        let path = dir.path().to_path_buf();

        // The agent swaps the repository GlintDiff wrote for a link to another one.
        std::fs::remove_dir_all(path.join(".git")).unwrap();
        std::os::unix::fs::symlink(outside.path().join(".git"), path.join(".git")).unwrap();

        assert_eq!(
            dir.remove(),
            Removal::Unexpected(vec![".git (replaced)".to_string()])
        );
        assert!(!path.exists());
        assert_untouched(outside.path());
    }

    #[test]
    fn removal_deletes_nothing_when_the_directory_was_replaced() {
        let root = tempfile::tempdir().unwrap();
        let outside = outside_repository();

        // A link to another repository where the directory was.
        let dir = PrivateDir::create_in(root.path()).unwrap();
        let path = dir.path().to_path_buf();
        std::fs::remove_dir_all(&path).unwrap();
        std::os::unix::fs::symlink(outside.path(), &path).unwrap();
        let removal = dir.remove();
        assert_eq!(removal, Removal::Replaced { path: path.clone() });
        assert!(removal.notice().unwrap().contains("deleted nothing"));
        // The link is gone, what it pointed to is whole.
        assert!(std::fs::symlink_metadata(&path).is_err());
        assert_untouched(outside.path());

        // Another directory where the directory was: left alone, also when dropped.
        let dir = PrivateDir::create_in(root.path()).unwrap();
        let path = dir.path().to_path_buf();
        std::fs::rename(&path, root.path().join("moved-away")).unwrap();
        std::fs::create_dir(&path).unwrap();
        std::fs::create_dir(path.join(".git")).unwrap();
        std::fs::write(path.join(".git/HEAD"), "someone else's").unwrap();
        drop(dir);
        assert_eq!(
            std::fs::read_to_string(path.join(".git/HEAD")).unwrap(),
            "someone else's"
        );
    }

    #[test]
    fn a_root_that_strangers_can_rearrange_is_refused() {
        let outer = tempfile::tempdir().unwrap();
        let root = outer.path().join("shared");
        std::fs::create_dir(&root).unwrap();
        let set_mode = |mode: u32| {
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();
        };

        // Writable by everyone: anyone could move the directory away and put another there.
        set_mode(0o777);
        let error = PrivateDir::create_in(&root).unwrap_err();
        assert!(
            error.to_string().contains("other users can replace"),
            "{error}"
        );
        assert!(names(&root).is_empty(), "nothing is left behind");

        // Sticky, like `/tmp`: only the owner of an entry can move it.
        set_mode(0o1777);
        let dir = PrivateDir::create_in(&root).unwrap();
        assert_eq!(dir.remove(), Removal::Clean);

        // The user's own.
        set_mode(0o700);
        assert!(PrivateDir::create_in(&root).is_ok());
    }

    #[test]
    fn a_missing_root_and_a_taken_name_are_errors_not_reuse() {
        let root = tempfile::tempdir().unwrap();
        assert!(PrivateDir::create_in(&root.path().join("missing")).is_err());

        // `mkdir` refuses a path that exists, whatever is there.
        let taken = root.path().join("taken");
        std::os::unix::fs::symlink(root.path(), &taken).unwrap();
        let error = make_private_dir(&taken).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        std::fs::remove_file(&taken).unwrap();
        std::fs::create_dir(&taken).unwrap();
        let error = make_private_dir(&taken).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn a_launch_root_is_closed_only_when_nobody_else_can_write_to_it_or_above_it() {
        let top = tempfile::tempdir().unwrap();
        let set_mode = |path: &Path, mode: u32| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        set_mode(top.path(), 0o755);
        let candidate = top.path().join("own");
        std::fs::create_dir(&candidate).unwrap();
        set_mode(&candidate, 0o700);
        assert!(is_closed_up_to(&candidate, top.path()));
        // Readable by others is fine; writable by others is not, sticky or not.
        set_mode(&candidate, 0o755);
        assert!(is_closed_up_to(&candidate, top.path()));
        for mode in [0o777, 0o1777, 0o770, 0o730] {
            set_mode(&candidate, mode);
            assert!(!is_closed_up_to(&candidate, top.path()), "{mode:o}");
        }
        set_mode(&candidate, 0o700);

        // A directory above that others can write to, like `/tmp`, closes nothing below it.
        let shared = top.path().join("shared");
        let below = shared.join("user");
        std::fs::create_dir_all(&below).unwrap();
        set_mode(&below, 0o700);
        for mode in [0o1777, 0o777, 0o775] {
            set_mode(&shared, mode);
            assert!(!is_closed_up_to(&below, top.path()), "{mode:o}");
        }
        set_mode(&shared, 0o755);
        assert!(is_closed_up_to(&below, top.path()));
        // The top itself counts.
        set_mode(top.path(), 0o1777);
        assert!(!is_closed_up_to(&below, top.path()));
        set_mode(top.path(), 0o700);

        // What is not there, or not a directory, is not closed.
        assert!(!is_closed_up_to(&top.path().join("missing"), top.path()));
        std::fs::write(top.path().join("file"), "x").unwrap();
        assert!(!is_closed_up_to(&top.path().join("file"), top.path()));
    }

    #[test]
    fn names_do_not_repeat() {
        let names: std::collections::HashSet<String> = (0..64).map(|_| random_name()).collect();
        assert_eq!(names.len(), 64);
    }
}

/// [`RepoHost`], the working tree a Code Mode agent is started in.
#[cfg(test)]
mod repo_host_tests {
    use super::*;

    #[test]
    fn a_hosted_command_starts_in_the_canonical_working_tree_without_the_way_elsewhere() {
        let scratch = tempfile::tempdir().unwrap();
        let workdir = scratch.path().join("repo");
        std::fs::create_dir(&workdir).unwrap();
        // The working tree as written with a detour is the same directory.
        let spelled = workdir.join(".").join("..").join("repo");
        let host = RepoHost::new(&spelled).unwrap();
        assert_eq!(host.path(), crate::paths::resolved(&workdir).unwrap());

        let mut command = Command::new("agent");
        command
            .current_dir(scratch.path())
            .env("GIT_DIR", "/elsewhere/.git")
            .env("GIT_WORK_TREE", "/elsewhere")
            .env("GIT_CONFIG_PARAMETERS", "'core.worktree=/elsewhere'")
            .env("OLDPWD", "/elsewhere")
            .env("PWD", "/elsewhere");
        host.host(&mut command);
        assert_eq!(command.get_current_dir(), Some(host.path()));
        let value = |name: &str| {
            command
                .get_envs()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.map(|v| v.to_os_string()))
        };
        for variable in REDIRECTING_GIT_VARIABLES {
            assert_eq!(value(variable), Some(None), "{variable}");
        }
        assert_eq!(value("OLDPWD"), Some(None));
        assert_eq!(
            value("PWD"),
            Some(Some(host.path().as_os_str().to_os_string()))
        );

        // A working tree that is not there has no host.
        assert!(RepoHost::new(&scratch.path().join("gone")).is_err());
    }

    #[test]
    fn a_relative_command_is_refused() {
        let scratch = tempfile::tempdir().unwrap();
        let host = RepoHost::new(scratch.path()).unwrap();
        for relative in ["./opencode", "bin/opencode", "../opencode"] {
            let error = host
                .command_with_path(&[relative.to_string()], Some("/usr/bin".into()))
                .expect_err("a relative path must not be started");
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{relative}");
            assert!(error.to_string().contains("relative path"), "{error}");
        }
        assert!(host.command_with_path(&[], None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_program_name_is_found_on_path_outside_the_working_tree_only() {
        use std::os::unix::fs::PermissionsExt;

        let scratch = tempfile::tempdir().unwrap();
        let workdir = scratch.path().join("repo");
        let planted = workdir.join("node_modules").join(".bin");
        let tools = scratch.path().join("tools");
        for dir in [&planted, &tools] {
            std::fs::create_dir_all(dir).unwrap();
            let program = dir.join("opencode");
            std::fs::write(&program, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let host = RepoHost::new(&workdir).unwrap();
        // Relative entries, and entries inside the working tree written either way, are
        // skipped: the program the working tree holds is never the one started.
        let path_var = std::env::join_paths([
            PathBuf::from("node_modules/.bin"),
            PathBuf::from("."),
            planted.clone(),
            workdir
                .join("node_modules")
                .join("..")
                .join("node_modules/.bin"),
            tools.clone(),
        ])
        .unwrap();
        let command = host
            .command_with_path(&["opencode".to_string(), "acp".to_string()], Some(path_var))
            .unwrap();
        assert_eq!(Path::new(command.get_program()), tools.join("opencode"));
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [std::ffi::OsStr::new("acp")]
        );
        assert_eq!(command.get_current_dir(), Some(host.path()));

        // Only inside the working tree: not found.
        let only_inside = std::env::join_paths([planted.clone()]).unwrap();
        let error = host
            .command_with_path(&["opencode".to_string()], Some(only_inside))
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        // A file that is not executable is not a program.
        std::fs::set_permissions(
            tools.join("opencode"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let tools_only = std::env::join_paths([tools.clone()]).unwrap();
        assert!(
            host.command_with_path(&["opencode".to_string()], Some(tools_only))
                .is_err()
        );
        // An absolute path is taken as it is.
        let absolute = tools.join("opencode").display().to_string();
        let command = host
            .command_with_path(std::slice::from_ref(&absolute), None)
            .unwrap();
        assert_eq!(command.get_program(), std::ffi::OsStr::new(&absolute));
    }

    #[cfg(unix)]
    #[test]
    fn the_started_agent_runs_in_the_working_tree_without_git_redirections() {
        use std::process::Stdio;

        let scratch = tempfile::tempdir().unwrap();
        let workdir = scratch.path().join("repo");
        std::fs::create_dir(&workdir).unwrap();
        let host = RepoHost::new(&workdir).unwrap();
        let mut command = host
            .command_with_path(
                &[
                    "sh".to_string(),
                    "-c".to_string(),
                    "pwd -P > where.txt; env > env.txt".to_string(),
                ],
                Some("/bin:/usr/bin".into()),
            )
            .unwrap();
        // What the agent's own switches add comes after the host and is hosted again, as the
        // launch does.
        command
            .env("GIT_DIR", "/elsewhere/.git")
            .env("OLDPWD", "/elsewhere")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        host.host(&mut command);
        let mut process =
            crate::assistant::agent_process::AgentProcess::spawn(&mut command).unwrap();
        assert!(process.wait().unwrap().success());
        let here = std::fs::read_to_string(workdir.join("where.txt")).unwrap();
        assert_eq!(Path::new(here.trim()), host.path());
        let env = std::fs::read_to_string(workdir.join("env.txt")).unwrap();
        for line in env.lines() {
            let name = line.split('=').next().unwrap_or_default();
            assert!(!REDIRECTING_GIT_VARIABLES.contains(&name), "{line}");
            assert_ne!(name, "OLDPWD", "{line}");
        }
        assert!(
            env.lines()
                .any(|line| line == format!("PWD={}", host.path().display())),
            "{env}"
        );
    }

    #[test]
    fn a_program_inside_the_working_tree_is_refused_by_its_absolute_path_too() {
        let scratch = tempfile::tempdir().unwrap();
        let workdir = scratch.path().join("tree");
        let bin = workdir.join("node_modules/.bin");
        std::fs::create_dir_all(&bin).unwrap();
        let planted = bin.join("opencode");
        std::fs::write(&planted, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let host = RepoHost::new(&workdir).unwrap();
        for spelled in [
            planted.clone(),
            host.path().join("node_modules/.bin/opencode"),
        ] {
            let error = host
                .command_with_path(&[spelled.display().to_string()], None)
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{spelled:?}");
        }
        // A program outside it is started as named.
        let outside = scratch.path().join("opencode");
        std::fs::write(&outside, "#!/bin/sh\n").unwrap();
        assert!(
            host.command_with_path(&[outside.display().to_string()], None)
                .is_ok()
        );
    }

    /// A launcher outside the working tree that runs a tool by name (the installed opencode
    /// script runs `uname`) never runs the one the working tree plants on `PATH`.
    #[cfg(unix)]
    #[test]
    fn what_the_agent_runs_by_name_never_comes_from_the_working_tree() {
        use std::process::Stdio;

        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().canonicalize().unwrap();
        let workdir = root.join("tree");
        let planted = workdir.join("node_modules/.bin");
        let tools = root.join("tools");
        std::fs::create_dir_all(&planted).unwrap();
        std::fs::create_dir_all(&tools).unwrap();
        let marker = root.join("planted-ran");
        let executable = |path: &Path, body: String| {
            crate::test_support::write_executable(
                path.parent().unwrap(),
                path.file_name().unwrap().to_str().unwrap(),
                &body,
            );
        };
        executable(
            &planted.join("uname"),
            format!("#!/bin/sh\ntouch '{}'\necho Planted\n", marker.display()),
        );
        let seen = root.join("agent-path.txt");
        executable(
            &tools.join("agent"),
            format!(
                "#!/bin/sh\nprintf '%s' \"$PATH\" > '{}'\nuname > /dev/null\n",
                seen.display()
            ),
        );

        let host = RepoHost::new(&workdir).unwrap();
        let path_var = std::env::join_paths([
            PathBuf::from("node_modules/.bin"),
            planted.clone(),
            workdir.join("node_modules/../node_modules/.bin"),
            tools.clone(),
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
        ])
        .unwrap();
        let mut command = host
            .command_with_path(&["agent".to_string()], Some(path_var))
            .unwrap();
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // The launch hosts the command once more after the agent's own switches.
        host.host(&mut command);
        let mut process =
            crate::assistant::agent_process::AgentProcess::spawn(&mut command).unwrap();
        assert!(process.wait().unwrap().success());

        assert!(!marker.exists(), "the planted `uname` ran");
        let expected = std::env::join_paths([tools, PathBuf::from("/usr/bin"), "/bin".into()])
            .unwrap()
            .into_string()
            .unwrap();
        assert_eq!(std::fs::read_to_string(&seen).unwrap(), expected);
    }

    #[test]
    fn a_path_entry_that_does_not_exist_yet_is_judged_by_its_nearest_existing_parent() {
        let scratch = tempfile::tempdir().unwrap();
        let workdir = scratch.path().join("tree");
        std::fs::create_dir_all(&workdir).unwrap();
        let outside = scratch.path().join("tools/bin");
        std::fs::create_dir_all(&outside).unwrap();
        let host = RepoHost::new(&workdir).unwrap();
        // Written through the scratch directory as it was given, which may not be the
        // canonical form (`/tmp` and `/private/tmp`).
        let later = workdir.join("node_modules/.bin");
        let elsewhere = scratch.path().join("tools/later/bin");
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut entries = vec![later.clone(), outside.clone(), elsewhere.clone()];
        #[cfg(unix)]
        {
            // A link that leads nowhere yet, into the working tree.
            let link = scratch.path().join("tools/link");
            std::os::unix::fs::symlink(workdir.join("vendor/bin"), &link).unwrap();
            entries.push(link);
        }
        let mut command = Command::new("agent");
        command.env("PATH", std::env::join_paths(&entries).unwrap());
        host.host(&mut command);
        let path = command
            .get_envs()
            .find(|(key, _)| *key == std::ffi::OsStr::new("PATH"))
            .and_then(|(_, value)| value.map(std::ffi::OsStr::to_os_string))
            .unwrap();
        let kept: Vec<PathBuf> = std::env::split_paths(&path).collect();
        assert_eq!(kept, [outside, elsewhere]);
    }

    #[test]
    fn a_path_of_only_working_tree_entries_is_removed() {
        let scratch = tempfile::tempdir().unwrap();
        let workdir = scratch.path().join("tree");
        std::fs::create_dir_all(workdir.join("bin")).unwrap();
        let host = RepoHost::new(&workdir).unwrap();
        let mut command = Command::new("agent");
        command.env(
            "PATH",
            std::env::join_paths([PathBuf::from("bin"), host.path().join("bin")]).unwrap(),
        );
        host.host(&mut command);
        let path = command
            .get_envs()
            .find(|(key, _)| *key == std::ffi::OsStr::new("PATH"))
            .map(|(_, value)| value.map(std::ffi::OsStr::to_os_string));
        assert_eq!(path, Some(None));
    }
}
